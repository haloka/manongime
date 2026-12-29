use std::borrow::Cow;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, RwLock};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as BASE64_STD;
use ime_context::ContextFeaturesV2;
use ime_engine::{
    EngineRequest, EngineWeights, T9EngineRequest, rank_and_format, rank_t9_candidates,
};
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
    IncrementalDecoder, Lexicon, LexiconLayerRole, SourceEntry,
    T9SidebarKind as CoreT9SidebarKind, T9SlotConstraint as CoreT9SlotConstraint, T9Weights,
    TolerancePolicy, encode, pinyin_matches_raw_input, stable_candidate_id,
};
use ime_lua::{
    LuaCandidate, LuaInputContext, LuaRuleEngine, set_local_utc_offset_minutes,
    validate_proposal_script as validate_lua_proposal,
};
use ime_p2p_quic::selection::{
    COLLAB_TIER_THRESHOLD_MS, FAST_LAN_SHORTCIRCUIT_MS, FAST_TIER_THRESHOLD_MS, FusionTier,
    fuse_remote_candidates,
};
use ime_p2p_quic::{
    ApplyPeerDirOutcome, CLIPBOARD_ACK_KIND, CLIPBOARD_DISABLED_KIND, CLIPBOARD_LATEST_KIND,
    CLIPBOARD_SYNC_KIND, CachedLanPeerAddrs, ClientKeySet, ClipboardSyncItemV1,
    ClipboardSyncLatestReqV1, CloudOnlinePeer, ComputePeerProbe, DEFAULT_FALLBACK_RELAY_MAP_URL,
    DEFAULT_HUB_BASE_URL, DEFAULT_STUN_PROBE_HOSTS, DEVICE_TOKEN_BYTES, DUAL_STUN_TOTAL_TIMEOUT_MS,
    DeviceCredentialsBlob, DualStunResult, HubClient, HubLinkPollResult, HubLinkSession,
    LAN_DISCOVERY_KEY_BYTES, MAX_CLIPBOARD_ENVELOPE_BYTES,
    MAX_CLIPBOARD_TEXT_BYTES,
    MAX_DATAGRAM_FRAME_BYTES, MAX_PAIRING_ENVELOPE_BYTES, MAX_PRFLX_CANDIDATES,
    MAX_PROBE_ENVELOPE_BYTES, MLDSA87_PUBKEY_BYTES, MLDSA87_SEED_BYTES, MlDsa87Identity, NatType,
    P2pClient, P2pConnection, P2pRecvStream, P2pStunMuxHandle, PairAckV2, PairRequestV2,
    PlatformKind, PreparedRelayOpen, QrPairingTicket, RELAY_READY_TIMEOUT, RelayError,
    RelayNodeClient, RelayWsConn, SHA384_BYTES, ServerTrustState, SignedEnvelope, SyncEnvelope,
    TransportError, TrustPolicy, TrustedPeer, VerifiedRelayMap, apply_verified_peer_directory,
    apply_verified_relay_map, compute_pair_request_proof, decode_mdns_secret_b64, decode_proof_b64,
    default_lan_probe_destinations, derive_sas_code, encode_hex, encode_proof_b64,
    export_pairing_ekm, extract_peer_mldsa87_pubkey, fetch_signed_relay_map_url,
    format_sas_grouped, format_uuid, generate_device_id, is_dev_loopback_hub_url,
    is_virtual_relay_addr, is_virtual_relay_ip, load_active_relay_map, match_mdns_tag16,
    open_relay_reusable_async, parse_uuid_bytes, probe_lan_peers, probe_peer_rtt,
    read_envelope_frame, recv_cnip_datagram, resolve_stun_addrs_v4_only, sanitize_device_name,
    select_best_compute_peer, send_cnip_datagram, sha384_bytes, spawn_relay_bridge,
    verify_pair_ack_proof, write_envelope_frame, write_envelope_frame_with_limit,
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

#[derive(Clone, Copy, Debug, PartialEq, Eq, uniffi::Enum)]
pub enum T9SidebarKind {
    FullSyllable,
    DigraphInitial,
    SingleInitial,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, uniffi::Enum)]
pub enum AutoCrdtSyncOutcomeFfi {
    /// Currently in `LOCAL_ONLY`, has no live QUIC session, or active connection is `RELAY`:
    /// skipped with zero serialization and zero network I/O.
    SkippedNotDirect,
    /// Completed bidirectional CRDT sync over a direct channel (`LAN` / `IPv6` / `STUN`)
    /// with no incremental changes on either side.
    SyncedUnchanged,
    /// Completed bidirectional CRDT sync over a direct channel with local or remote updates.
    SyncedChanged,
}

#[derive(Clone, Debug, PartialEq, Eq, uniffi::Record)]
pub struct T9SyllableSpan {
    pub start_digit: u32,
    pub end_digit: u32,
    pub syllable: String,
}

#[derive(Clone, Debug, PartialEq, Eq, uniffi::Record)]
pub struct T9SlotConstraint {
    pub start_digit: u32,
    pub end_digit: u32,
    pub syllable: String,
}

#[derive(Clone, Debug, PartialEq, Eq, uniffi::Record)]
pub struct T9SlotOption {
    pub start_digit: u32,
    pub end_digit: u32,
    pub syllable: String,
    pub is_cross_boundary: bool,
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
    /// True only for T9 tail-completion predictions that assume extra unpressed digits.
    /// Always false for exact T9 matches, 26-key decoding, local rules, and remote rerank results.
    pub is_tail_completion: bool,
    /// Optional local final score scaled by 1000 (`(score * 1000.0).round() as i32`) so Kotlin can
    /// pass real local score gaps into `request_remote_rerank_stable`; `None` for non-scored rows.
    pub score_milli: Option<i32>,
    /// True only for losslessly soft-folded low-confidence remote-reranked candidates (never hard-deleted).
    pub is_low_confidence: bool,
    /// Pure `'2'..'9'` digit-interval syllable spans for T9 candidates (empty for 26-key / rules).
    pub syllable_spans: Vec<T9SyllableSpan>,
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
    /// True only on genuine remote transport/timeout failures (non-`FrameTooLarge` send failure,
    /// wait timeout, waiter dropped on disconnect, or `elapsed_ms > COLLAB_TIER_THRESHOLD_MS`).
    /// Always false for `Password`/`LocalOnly`, skipped/oversized requests, offline peer, or cancels.
    pub timed_out: bool,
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
    pub kind: T9SidebarKind,
}

#[derive(Clone, Debug, PartialEq, Eq, uniffi::Record)]
pub struct T9DecodeResult {
    pub pinyin_display: String,
    pub normalized_pinyin: String,
    pub sidebar: Vec<T9SidebarItem>,
    pub candidates: Vec<FfiCandidate>,
    /// Number of exact full-input candidates (not tail completion, consumed_bytes == 0).
    pub exact_candidate_count: u32,
    /// Raw byte length of `digits` (including trailing `'`) matched by full-input decoding.
    pub matched_digits_bytes: u32,
    /// True when exact full-input candidates span >= 2 distinct syllable readings.
    pub has_ambiguous_readings: bool,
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

fn now_unix_secs() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .ok()
        .and_then(|d| i64::try_from(d.as_secs()).ok())
        .unwrap_or(0)
}

#[derive(uniffi::Object)]
pub struct HubLinkPendingSession {
    client: HubClient,
    session: HubLinkSession,
    client_keys: ClientKeySet,
    allow_dev: bool,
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
    let allow_dev = is_dev_loopback_hub_url(base_url);
    let client = HubClient::new(base_url).map_err(|e| FfiError::Engine(e.to_string()))?;
    let session = client
        .start_link(&identity, &clean_name, PlatformKind::Android, false)
        .map_err(|e| FfiError::Engine(format!("start_hub_link failed: {e}")))?;
    Ok(Arc::new(HubLinkPendingSession {
        client,
        session,
        client_keys: ClientKeySet::embedded(),
        allow_dev,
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
            .poll_link(&self.session, &self.client_keys, self.allow_dev)
            .map_err(|e| FfiError::Engine(format!("poll_link failed: {e}")))?
        {
            HubLinkPollResult::Pending => Ok(HubLinkPollOutcome::Pending),
            HubLinkPollResult::Expired => Ok(HubLinkPollOutcome::Expired),
            HubLinkPollResult::Linked {
                user_id,
                self_device_id,
                device_token,
                passport,
                passport_expires_at_unix,
                peer_directory,
                relay_map,
                relay_map_envelope,
            } => {
                if peer_directory.uid != user_id {
                    return Err(FfiError::Engine(
                        "link/poll user_id disagrees with signed PeerDirectory uid".to_owned(),
                    ));
                }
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
                apply_verified_peer_directory(&mut blob, &peer_directory, true)
                    .map_err(|e| FfiError::Engine(format!("verify peer_directory: {e}")))?;
                let _ = apply_verified_relay_map(&mut blob, &relay_map, *relay_map_envelope);
                blob.passport = Some(passport);
                blob.passport_expires_at_unix = passport_expires_at_unix;
                blob.passport_refreshed_at_unix = now_unix_secs();
                let peer_count = u32::try_from(
                    blob.trusted_peers
                        .iter()
                        .filter(|p| p.device_id != final_self_id)
                        .count(),
                )
                .unwrap_or(u32::MAX);
                let updated_credentials_json = blob
                    .to_json_bytes()
                    .map_err(|e| FfiError::Engine(e.to_string()))?;
                Ok(HubLinkPollOutcome::Linked {
                    updated_credentials_json,
                    self_device_id_hex: format_uuid(&final_self_id),
                    peer_count,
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
    blob.clear_hub_account_state();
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
    blob.clear_hub_account_state();
    let updated = blob
        .to_json_bytes()
        .map_err(|e| FfiError::Engine(e.to_string()))?;
    Ok(Some(updated))
}

#[derive(Clone, Default, Serialize, Deserialize)]
struct HubCredentialsUpdate {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    expected_token_sha384_hex: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    user_id: Option<[u8; 16]>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    user_epoch: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    dir_seq: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    peer_directory_sha384: Option<Vec<u8>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    lan_discovery_key: Option<[u8; LAN_DISCOVERY_KEY_BYTES]>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    passport: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    passport_expires_at_unix: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    passport_refreshed_at_unix: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    relay_map_envelope: Option<SignedEnvelope>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    relay_map_seq: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    relay_map_sha384: Option<Vec<u8>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    hub_trusted_peers: Option<Vec<TrustedPeer>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    authenticated_lan_addr: Option<([u8; 16], String)>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    authenticated_lan_addrs: Vec<([u8; 16], String)>,
}

impl HubCredentialsUpdate {
    fn merge_from(&mut self, incoming: Self) {
        if incoming.expected_token_sha384_hex.is_some() {
            self.expected_token_sha384_hex = incoming.expected_token_sha384_hex.clone();
        }
        if let Some(new_dir_seq) = incoming.dir_seq {
            if self.dir_seq.is_none_or(|cur| new_dir_seq >= cur) {
                self.dir_seq = Some(new_dir_seq);
                if incoming.user_id.is_some() {
                    self.user_id = incoming.user_id;
                }
                if incoming.user_epoch.is_some() {
                    self.user_epoch = incoming.user_epoch;
                }
                if incoming.peer_directory_sha384.is_some() {
                    self.peer_directory_sha384 = incoming.peer_directory_sha384.clone();
                }
                if incoming.lan_discovery_key.is_some() {
                    self.lan_discovery_key = incoming.lan_discovery_key;
                }
                if incoming.hub_trusted_peers.is_some() {
                    self.hub_trusted_peers = incoming.hub_trusted_peers.clone();
                }
            }
        }
        if let Some(ref pass) = incoming.passport {
            if !pass.is_empty() {
                self.passport = Some(pass.clone());
                self.passport_expires_at_unix = incoming.passport_expires_at_unix;
                self.passport_refreshed_at_unix = incoming.passport_refreshed_at_unix;
            }
        }
        if let (Some(env), Some(new_seq)) = (&incoming.relay_map_envelope, incoming.relay_map_seq) {
            if self.relay_map_seq.is_none_or(|cur| new_seq >= cur) {
                self.relay_map_envelope = Some(env.clone());
                self.relay_map_seq = Some(new_seq);
                self.relay_map_sha384 = incoming.relay_map_sha384.clone();
            }
        }
        let mut push_lan = |pair: ([u8; 16], String)| {
            if !self.authenticated_lan_addrs.contains(&pair) {
                if self.authenticated_lan_addrs.len() >= 16 {
                    self.authenticated_lan_addrs.remove(0);
                }
                self.authenticated_lan_addrs.push(pair);
            }
        };
        if let Some(prev_single) = self.authenticated_lan_addr.take() {
            push_lan(prev_single);
        }
        if let Some(single) = incoming.authenticated_lan_addr.clone() {
            push_lan(single);
        }
        for pair in &incoming.authenticated_lan_addrs {
            push_lan(pair.clone());
        }
        if self.authenticated_lan_addrs.len() == 1 {
            self.authenticated_lan_addr = self.authenticated_lan_addrs.first().cloned();
        }
    }
}

impl Drop for HubCredentialsUpdate {
    fn drop(&mut self) {
        if let Some(key) = &mut self.lan_discovery_key {
            key.zeroize();
        }
        if let Some(pass) = &mut self.passport {
            pass.zeroize();
        }
    }
}

/// Atomically merges an in-memory refreshed `Passport` / `PeerDirectory` / `RelayMap` /
/// ML-DSA-87-authenticated LAN address cache delta produced by `MobileImeSession` into the
/// Android Keystore-backed `DeviceCredentialsBlob` JSON without lost updates.
#[uniffi::export]
pub fn merge_hub_credentials_update(
    mut current_credentials_json: Vec<u8>,
    mut update_json: Vec<u8>,
) -> Result<Option<Vec<u8>>, FfiError> {
    let blob_res = DeviceCredentialsBlob::from_json_bytes(&current_credentials_json);
    current_credentials_json.zeroize();
    let upd_res = serde_json::from_slice::<HubCredentialsUpdate>(&update_json);
    update_json.zeroize();
    let mut blob =
        blob_res.map_err(|e| FfiError::Engine(format!("invalid credentials json: {e}")))?;
    let upd = upd_res.map_err(|e| FfiError::Engine(format!("invalid credentials update: {e}")))?;

    let mut changed = false;
    let token_ok = match upd.expected_token_sha384_hex.as_deref() {
        Some(expected) => {
            let exp_lower = expected.trim().to_ascii_lowercase();
            blob.device_token.as_ref().is_some_and(|tok| {
                let actual = encode_hex(&sha384_bytes(tok));
                constant_time_eq(actual.as_bytes(), exp_lower.as_bytes())
            })
        }
        None => true,
    };

    if token_ok {
        if let Some(new_dir_seq) = upd.dir_seq {
            let dir_seq_allowed = new_dir_seq > blob.dir_seq
                || (new_dir_seq == blob.dir_seq
                    && (blob.peer_directory_sha384.is_none()
                        || upd.peer_directory_sha384.as_deref()
                            == blob.peer_directory_sha384.as_deref()));
            if dir_seq_allowed {
                if let Some(uid) = upd.user_id {
                    if blob.user_id.is_none_or(|u| u == [0_u8; 16] || u == uid)
                        && blob.user_id != Some(uid)
                    {
                        blob.user_id = Some(uid);
                        changed = true;
                    }
                }
                if let Some(ep) = upd.user_epoch {
                    if ep > blob.user_epoch {
                        blob.user_epoch = ep;
                        changed = true;
                    }
                }
                if new_dir_seq > blob.dir_seq {
                    blob.dir_seq = new_dir_seq;
                    changed = true;
                }
                if let Some(sha) = upd.peer_directory_sha384.clone() {
                    if blob.peer_directory_sha384.as_deref() != Some(sha.as_slice()) {
                        blob.peer_directory_sha384 = Some(sha);
                        changed = true;
                    }
                }
                if let Some(key) = upd.lan_discovery_key {
                    if blob.lan_discovery_key != Some(key) {
                        blob.lan_discovery_key = Some(key);
                        changed = true;
                    }
                }
                if let Some(hub_peers) = &upd.hub_trusted_peers {
                    let mut next_peers: Vec<TrustedPeer> = blob
                        .trusted_peers
                        .iter()
                        .filter(|p| !p.hub_only)
                        .cloned()
                        .collect();
                    for p in hub_peers {
                        if p.device_id == blob.device_id
                            || p.validate().is_err()
                            || blob.is_peer_revoked(&p.device_id, &p.pubkey_sha384)
                        {
                            continue;
                        }
                        let qr_conflict = next_peers.iter().any(|t| {
                            !t.hub_only
                                && ((t.device_id == p.device_id
                                    && t.pubkey_sha384 != p.pubkey_sha384)
                                    || (t.pubkey_sha384 == p.pubkey_sha384
                                        && t.device_id != p.device_id))
                        });
                        if qr_conflict {
                            continue;
                        }
                        if let Some(qr) = next_peers.iter_mut().find(|t| {
                            !t.hub_only
                                && t.device_id == p.device_id
                                && t.pubkey_sha384 == p.pubkey_sha384
                        }) {
                            qr.device_name = p.device_name.clone();
                            qr.can_serve_compute = p.can_serve_compute;
                            continue;
                        }
                        let mut tp = p.clone();
                        tp.hub_only = true;
                        next_peers.push(tp);
                    }
                    if next_peers != blob.trusted_peers {
                        blob.trusted_peers = next_peers;
                        let valid_ids: HashSet<[u8; 16]> =
                            blob.trusted_peers.iter().map(|p| p.device_id).collect();
                        blob.cached_lan_addrs
                            .retain(|c| valid_ids.contains(&c.device_id));
                        changed = true;
                    }
                }
            }
        }
        if let Some(ref pass) = upd.passport {
            if !pass.is_empty() {
                let new_exp = upd.passport_expires_at_unix.unwrap_or(0);
                let new_ref = upd.passport_refreshed_at_unix.unwrap_or(0);
                let is_newer_or_fresh = new_exp > blob.passport_expires_at_unix
                    || (new_exp == blob.passport_expires_at_unix
                        && blob.passport.as_deref() != Some(pass.as_str()));
                if is_newer_or_fresh {
                    blob.passport = Some(pass.clone());
                    blob.passport_expires_at_unix = new_exp;
                    blob.passport_refreshed_at_unix = new_ref;
                    changed = true;
                }
            }
        }
    }

    if let (Some(env), Some(new_seq)) = (&upd.relay_map_envelope, upd.relay_map_seq) {
        if new_seq > blob.relay_map_seq
            || (blob.relay_map_envelope.is_none() && new_seq >= blob.relay_map_seq)
        {
            blob.relay_map_envelope = Some(env.clone());
            blob.relay_map_seq = new_seq;
            blob.relay_map_sha384 = upd.relay_map_sha384.clone();
            changed = true;
        }
    }

    let mut lan_updates: Vec<([u8; 16], &str)> = Vec::new();
    if let Some((dev_id, ref addr_str)) = upd.authenticated_lan_addr {
        lan_updates.push((dev_id, addr_str.as_str()));
    }
    for (dev_id, addr_str) in &upd.authenticated_lan_addrs {
        lan_updates.push((*dev_id, addr_str.as_str()));
    }
    for (dev_id, addr_str) in lan_updates {
        let peer_is_active = blob.trusted_peers.iter().any(|p| {
            p.device_id == dev_id
                && p.device_id != blob.device_id
                && p.validate().is_ok()
                && !blob.is_peer_revoked(&p.device_id, &p.pubkey_sha384)
        });
        if peer_is_active {
            if let Ok(sa) = addr_str.parse::<SocketAddr>() {
                if blob.record_authenticated_lan_addr(dev_id, sa, cfg!(test)) {
                    changed = true;
                }
            }
        }
    }

    if !changed {
        return Ok(None);
    }
    let out = blob
        .to_json_bytes()
        .map_err(|e| FfiError::Engine(e.to_string()))?;
    Ok(Some(out))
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

#[derive(Default)]
struct MobileUserDataState {
    data: UserData,
    local_node_id: Option<[u8; 8]>,
    dirty_seq: u64,
    saved_seq: u64,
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
    for reading in readings.keys().take(32) {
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

fn user_reading_satisfies_constraints(
    reading: &str,
    locked_count: usize,
    matched_digit_len: usize,
    constraints: &[CoreT9SlotConstraint],
) -> bool {
    if constraints.is_empty() {
        return true;
    }
    let syls: Vec<&str> = reading.split_ascii_whitespace().collect();
    if syls.len() <= locked_count {
        return false;
    }
    let unlocked = &syls[locked_count..];
    let total_letters: usize = unlocked
        .iter()
        .map(|s| {
            s.chars()
                .filter(|&ch| ime_pinyin::letter_to_t9_digit(ch).is_some())
                .count()
        })
        .sum();
    let mut spans = Vec::<(usize, usize, &str)>::with_capacity(unlocked.len());
    if total_letters == matched_digit_len {
        let mut cursor = 0_usize;
        for &syl in unlocked {
            let len = syl
                .chars()
                .filter(|&ch| ime_pinyin::letter_to_t9_digit(ch).is_some())
                .count();
            spans.push((cursor, cursor + len, syl));
            cursor += len;
        }
    } else if unlocked.len() == matched_digit_len {
        for (idx, &syl) in unlocked.iter().enumerate() {
            spans.push((idx, idx + 1, syl));
        }
    } else {
        // Ambiguous jianpin / mismatched length cannot be proven compatible under active constraints.
        return false;
    }
    constraints.iter().all(|c| {
        spans.iter().any(|&(s, e, syl)| {
            s == c.start_digit && e == c.end_digit && syl == c.syllable
        }) && spans.iter().all(|&(s, e, syl)| {
            e <= c.start_digit
                || s >= c.end_digit
                || (s == c.start_digit && e == c.end_digit && syl == c.syllable)
        })
    })
}

#[allow(clippy::too_many_arguments)]
fn merge_t9_user_terms_into_resolution(
    user_data: &UserData,
    clean_locked: &[String],
    engine_digits: &str,
    matched_digit_len: usize,
    constraints: &[CoreT9SlotConstraint],
    has_exact_paths: bool,
    resolution: &mut CandidateResolution,
    path_penalties: &mut BTreeMap<String, f32>,
    path_is_tail: &mut BTreeMap<String, bool>,
) -> std::io::Result<HashSet<u64>> {
    let mut own = HashSet::<u64>::new();
    let base_anchor = resolution
        .candidates
        .first()
        .map_or(10.0, |candidate| candidate.weight.max(10.0));
    let score_kind = resolution
        .candidates
        .first()
        .map_or(CandidateScoreKind::DecoderLogScore, |c| c.score_kind);
    let mut changed = false;

    // Collect eligible readings BEFORE mutably borrowing `resolution` / `path_penalties` /
    // `path_is_tail`: match user terms ONLY on non-tail paths (and zero-penalty exact paths when
    // `has_exact_paths` is true, so penalized Lane-C jianpin paths like `64 -> ni hao` can NEVER
    // hijack exact full-syllable `64 -> ni`).
    let mut eligible_readings = Vec::<String>::new();
    let mut seen_readings = HashSet::<String>::new();
    for cand in &resolution.candidates {
        if cand.pinyin.is_empty()
            || cand.pinyin.len() > ime_user_data::MAX_PINYIN_BYTES
            || cand.pinyin.split_ascii_whitespace().count() > ime_user_data::MAX_PINYIN_SYLLABLES
        {
            continue;
        }
        let is_tail = path_is_tail.get(&cand.pinyin).copied().unwrap_or(false);
        let pen = path_penalties.get(&cand.pinyin).copied().unwrap_or(0.0);
        if !is_tail
            && (!has_exact_paths || pen <= 0.01)
            && seen_readings.insert(cand.pinyin.clone())
        {
            eligible_readings.push(cand.pinyin.clone());
            if eligible_readings.len() >= 32 {
                break;
            }
        }
    }

    let mut apply_ranked = |ranked: ime_user_data::RankedUserTerm, promote_to_own: bool| {
        let syllables = ranked.entry.pinyin.split_ascii_whitespace().count().max(1);
        let stable_id = stable_candidate_id(&ranked.entry.text, &ranked.entry.pinyin);
        let boosted_weight = base_anchor + ranked.score;
        if promote_to_own && ranked.entry.origin != TermOrigin::Imported {
            own.insert(stable_id);
        }
        path_penalties
            .entry(ranked.entry.pinyin.clone())
            .and_modify(|p| *p = p.min(0.0))
            .or_insert(0.0);
        path_is_tail.insert(ranked.entry.pinyin.clone(), false);
        if let Some(existing) = resolution.candidates.iter_mut().find(|candidate| {
            candidate.stable_id == stable_id
                || (candidate.term == ranked.entry.text && candidate.pinyin == ranked.entry.pinyin)
        }) {
            existing.weight = existing.weight.max(boosted_weight);
            existing.source_role = LexiconLayerRole::Trusted;
            existing.terms = vec![ranked.entry.text.clone()];
            existing.term_pinyin = vec![ranked.entry.pinyin.clone()];
            existing.lexical_coverage = DecodedLexicalCoverage {
                covered_syllables: syllables,
                total_syllables: syllables,
            };
        } else {
            resolution.candidates.push(Candidate {
                stable_id,
                term: ranked.entry.text.clone(),
                pinyin: ranked.entry.pinyin.clone(),
                weight: boosted_weight,
                score_kind,
                source_role: LexiconLayerRole::Trusted,
                lexical_coverage: DecodedLexicalCoverage {
                    covered_syllables: syllables,
                    total_syllables: syllables,
                },
                terms: vec![ranked.entry.text],
                term_pinyin: vec![ranked.entry.pinyin],
            });
        }
        changed = true;
    };

    for reading in eligible_readings {
        for ranked in user_data.query(&reading, 16, false)? {
            if user_reading_satisfies_constraints(
                &ranked.entry.pinyin,
                clean_locked.len(),
                matched_digit_len,
                constraints,
            ) {
                apply_ranked(ranked, true);
            }
        }
    }
    for ranked in user_data.query_t9_digits(engine_digits, clean_locked, 16, false)? {
        if user_reading_satisfies_constraints(
            &ranked.entry.pinyin,
            clean_locked.len(),
            matched_digit_len,
            constraints,
        ) {
            apply_ranked(ranked, true);
        }
    }
    if !has_exact_paths {
        for ranked in user_data.query_t9_jianpin(engine_digits, clean_locked, 8, false)? {
            if user_reading_satisfies_constraints(
                &ranked.entry.pinyin,
                clean_locked.len(),
                matched_digit_len,
                constraints,
            ) {
                apply_ranked(ranked, true);
            }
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
    let rule = ime_lexicon::standalone_table::DEFAULT_STANDALONE_TERMS;
    let reach = ime_lexicon::standalone_table::STANDALONE_REACH;
    let characters = ime_lexicon::standalone_table::characters(&rule);
    lexicon.set_standalone_extension(Some(ime_lexicon::StandaloneExtension {
        characters,
        reach,
        edges: rule.edges,
        results: rule.results,
    }));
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
const P2P_COOLDOWN_BACKOFF_SECS: [u64; 4] = [5, 15, 30, 60];
const HUB_PEERS_CACHE_SECS: u64 = 60;
const STUN_NAT_CACHE_SECS: u64 = 60;
const PASSPORT_REFRESH_INTERVAL_SECS: i64 = 24 * 60 * 60;
const PASSPORT_MIN_REMAINING_SECS: i64 = 60 * 60;
const MAX_CONCURRENT_RELAY_NODES: usize = 4;
const P2P_LAN_RACE_BUDGET_MS: u64 = 1_500;
const P2P_WAN_RACE_BUDGET_MS: u64 = 7_000;
const P2P_LAN_HEADSTART_MS: u64 = 150;
const P2P_RELAY_HEADSTART_MS: u64 = 1_200;
const P2P_TIGHT_RELAY_HEADSTART_MS: u64 = 400;
const L0_LAN_PROBE_TIMEOUT_MS: u64 = 120;
const HUB_GET_PEERS_TIMEOUT_MS: u64 = 1_500;
const PUNCH_DIAL_DELAY_MS: u64 = 120;
const PUNCH_PRFLX_LISTEN_WINDOW_MS: u64 = 1_500;
const PUNCH_CONNECT_TIMEOUT_MS: u64 = 2_200;
const LAN_CONNECT_TIMEOUT_MS: u64 = 1_200;
const IPV6_PUNCH_DIAL_DELAY_MS: u64 = 80;
const IPV6_PUNCH_RETRY_DELAY_MS: u64 = 180;
const IPV6_PUNCH_CONNECT_TIMEOUT_MS: u64 = 900;
const IPV6_DIRECT_CONNECT_TIMEOUT_MS: u64 = 1_200;
const RELAY_OPEN_TIMEOUT: Duration = Duration::from_secs(3);
const RELAY_CONNECT_TIMEOUT: Duration = Duration::from_secs(4);
const RELAY_WAIT_READY_TIMEOUT: Duration = Duration::from_secs(4);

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

async fn resolve_mobile_stun_addrs(
    relay_map: Option<&VerifiedRelayMap>,
    allow_dev: bool,
    stun_probe_override: Option<&[SocketAddr]>,
) -> Vec<SocketAddr> {
    if let Some(ov) = stun_probe_override {
        return ov
            .iter()
            .copied()
            .filter(|a| a.is_ipv4() && !is_virtual_relay_addr(*a))
            .collect();
    }
    if let Ok(raw) = std::env::var("CNIME_STUN_PROBE_ADDR") {
        let hosts: Vec<String> = raw
            .split(',')
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToOwned::to_owned)
            .collect();
        if !hosts.is_empty() {
            return resolve_stun_addrs_v4_only(&hosts).await;
        }
    }
    if let Some(rm) = relay_map {
        for node in rm.sorted_nodes() {
            if !node.stun_addrs.is_empty() {
                return resolve_stun_addrs_v4_only(&node.stun_addrs).await;
            }
        }
        if allow_dev {
            return Vec::new();
        }
    }
    if allow_dev {
        return Vec::new();
    }
    let defaults: Vec<String> = DEFAULT_STUN_PROBE_HOSTS
        .iter()
        .map(|s| (*s).to_owned())
        .collect();
    resolve_stun_addrs_v4_only(&defaults).await
}

fn perform_crdt_sync_bi_stream(
    rt: &tokio::runtime::Runtime,
    conn: &P2pConnection,
    chunks_b64: &[String],
) -> Result<Result<(bool, Vec<Vec<u8>>), String>, ()> {
    rt.block_on(async {
        tokio::time::timeout(Duration::from_secs(15), async {
            let (mut send, mut recv) = conn
                .open_bi()
                .await
                .map_err(|e| format!("open sync stream: {e}"))?;
            // Stream one CRDT chunk per envelope frame (<= 4 MiB) so arbitrarily large
            // user data snapshots synchronize without hitting single-frame limits.
            for chunk_b64 in chunks_b64 {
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
        .map_err(|_| ())
    })
}

fn truncate_left_context_tail(raw: &str, max_chars: usize, max_bytes: usize) -> String {
    let mut bytes_kept = 0_usize;
    let mut start_byte = raw.len();
    for (chars_kept, (idx, ch)) in raw.char_indices().rev().enumerate() {
        let ch_len = ch.len_utf8();
        if chars_kept >= max_chars || bytes_kept + ch_len > max_bytes {
            break;
        }
        bytes_kept += ch_len;
        start_byte = idx;
    }
    raw[start_byte..].to_owned()
}

const MAX_INCOMING_CLIPBOARD_QUEUE: usize = 16;
const MAX_DATAGRAM_WAITERS: usize = 16;
static MOBILE_CLIP_ITEM_SEQ: AtomicU64 = AtomicU64::new(1);
static DATAGRAM_WAITER_SEQ: AtomicU64 = AtomicU64::new(1);

type DatagramWaiterKey = (u8, u64);
type DatagramWaiterMap =
    Arc<Mutex<HashMap<DatagramWaiterKey, (u64, tokio::sync::oneshot::Sender<Frame>)>>>;
struct PreparedRemoteRankRequest {
    bytes: Vec<u8>,
    sent_base_scores: HashMap<usize, f32>,
    skipped_overlong_candidate: bool,
}

enum DatagramWaitError {
    Timeout,
    Cancelled,
    Closed,
}

enum DatagramOutcome {
    Received {
        frame: Frame,
        elapsed_ms: u32,
        cancel_rx: tokio::sync::watch::Receiver<u64>,
        start_cancel_gen: u64,
    },
    TimedOut,
    NotSentOrCancelled,
}

fn spawn_datagram_rx_router(
    runtime: &tokio::runtime::Runtime,
    conn: P2pConnection,
    waiters: DatagramWaiterMap,
) -> tokio::task::JoinHandle<()> {
    runtime.spawn(async move {
        loop {
            match recv_cnip_datagram(&conn).await {
                Ok(frame) => {
                    let key = (frame.header.kind as u8, frame.header.generation);
                    let entry = waiters.lock().ok().and_then(|mut map| map.remove(&key));
                    if let Some((_, tx)) = entry {
                        let _ = tx.send(frame);
                    }
                }
                Err(_) => {
                    if let Ok(mut map) = waiters.lock() {
                        map.clear();
                    }
                    break;
                }
            }
        }
    })
}

fn score_to_milli(score: f32) -> Option<i32> {
    if !score.is_finite() {
        return None;
    }
    let scaled = (f64::from(score) * 1000.0).round();
    Some(scaled.clamp(f64::from(i32::MIN), f64::from(i32::MAX)) as i32)
}

fn term_matches_reading(lexicon: &Lexicon, term: &str, reading: &str) -> bool {
    let chars: Vec<char> = term.chars().collect();
    let syls: Vec<&str> = reading.split_ascii_whitespace().collect();
    if chars.is_empty() || chars.len() != syls.len() {
        return false;
    }
    if lexicon.term_weight(term, reading).ok().flatten().is_some() {
        return true;
    }
    let mut single = [0_u8; 4];
    chars.iter().zip(syls.iter()).all(|(&ch, &syl)| {
        let s = ch.encode_utf8(&mut single);
        lexicon.term_weight(s, syl).ok().flatten().is_some()
    })
}

#[derive(Clone)]
struct CandidateRow {
    text: String,
    pinyin: String,
    consumed: usize,
    is_tail_completion: bool,
    score_milli: Option<i32>,
    syllable_spans: Vec<T9SyllableSpan>,
}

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
    if is_virtual_relay_ip(ip) || ip.is_loopback() || ip.is_unspecified() || ip.is_multicast() {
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

struct ActiveRelayResources {
    cancel_tx: tokio::sync::watch::Sender<bool>,
    bridge_handle: tokio::task::JoinHandle<Result<(), RelayError>>,
    mux: P2pStunMuxHandle,
    virtual_addr: SocketAddr,
    closed: bool,
}

impl ActiveRelayResources {
    fn shutdown(&mut self) {
        if self.closed {
            return;
        }
        self.closed = true;
        let _ = self.cancel_tx.send(true);
        self.mux.close_relay_slot_for_addr(self.virtual_addr);
        self.bridge_handle.abort();
    }
}

impl Drop for ActiveRelayResources {
    fn drop(&mut self) {
        self.shutdown();
    }
}

async fn wait_flag_or_timeout(rx: &mut tokio::sync::watch::Receiver<bool>, dur: Duration) {
    if *rx.borrow() {
        return;
    }
    let wait_true = async {
        while !*rx.borrow_and_update() {
            if rx.changed().await.is_err() {
                break;
            }
        }
    };
    let _ = tokio::time::timeout(dur, wait_true).await;
}

async fn wait_cancel_gen(rx: &mut tokio::sync::watch::Receiver<u64>, start_gen: u64) {
    while *rx.borrow_and_update() == start_gen {
        if rx.changed().await.is_err() {
            std::future::pending::<()>().await;
        }
    }
}

fn close_probed_candidates(candidates: Vec<ProbedCandidate>, reason: &[u8]) {
    for mut cand in candidates {
        cand.conn.close(0u32.into(), reason);
        if let Some(mut relay) = cand.relay.take() {
            relay.shutdown();
        }
    }
}

#[derive(Clone, Debug)]
struct MergedCloudPeer {
    device_id: [u8; 16],
    device_name: String,
    can_serve_compute: bool,
    online: bool,
    lan_addrs: Vec<String>,
    ipv6_addrs: Vec<String>,
    stun_ipv4: Option<String>,
    nat_type: NatType,
    infer_benchmark_ms: i16,
    on_ac_power: bool,
    signal_base_url: String,
}

#[derive(Clone)]
struct DialTarget {
    device_id: Option<[u8; 16]>,
    relay_target: Option<[u8; 16]>,
    signal_base_url: Option<String>,
    peer_nat_type: NatType,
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
    peer_max_rank_candidate_chars: usize,
    relay: Option<ActiveRelayResources>,
    telemetry: Arc<DialAttemptTelemetry>,
    signal_base_url: Option<String>,
}

type TrustedPeerMeta = ([u8; SHA384_BYTES], [u8; 16], String);
type TrustedPeerMetaList = Arc<Vec<TrustedPeerMeta>>;
type CloudNodePeersEntry = (String, String, i32, Vec<CloudOnlinePeer>);
type MultinodePeersResult = (bool, bool, Vec<CloudNodePeersEntry>);
type PassportRefreshOutcome =
    Result<ime_p2p_quic::PassportRefreshResult, ime_p2p_quic::HubError>;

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

async fn connect_any_v6(
    c6: &Arc<P2pClient>,
    addrs: &[SocketAddr],
    per_connect_timeout: Duration,
) -> Option<P2pConnection> {
    if addrs.is_empty() {
        return None;
    }
    let mut set: tokio::task::JoinSet<Option<P2pConnection>> = tokio::task::JoinSet::new();
    for &addr6 in addrs.iter().take(6) {
        let c6_i = Arc::clone(c6);
        set.spawn(async move {
            tokio::time::timeout(per_connect_timeout, c6_i.connect(addr6))
                .await
                .ok()
                .and_then(Result::ok)
        });
    }
    while let Some(joined) = set.join_next().await {
        if let Ok(Some(conn)) = joined {
            set.abort_all();
            return Some(conn);
        }
    }
    None
}

#[derive(Default)]
struct DialAttemptTelemetry {
    attempted_lan: AtomicBool,
    attempted_punch: AtomicBool,
    skipped_symmetric_nat: AtomicBool,
    stun_probe_failed: AtomicBool,
    relay_pair_timeout: AtomicBool,
    relay_unreachable: AtomicBool,
}

#[derive(Clone)]
struct DialCloudContext {
    self_device_id: [u8; 16],
    passport: Zeroizing<String>,
    relay_map: VerifiedRelayMap,
    lan_discovery_key: Option<[u8; LAN_DISCOVERY_KEY_BYTES]>,
    allow_dev: bool,
}

impl Drop for DialCloudContext {
    fn drop(&mut self) {
        if let Some(ref mut key) = self.lan_discovery_key {
            key.zeroize();
        }
    }
}

fn has_local_ipv6_udp_route(addr: SocketAddr) -> bool {
    if !addr.is_ipv6() {
        return false;
    }
    let Ok(sock) = std::net::UdpSocket::bind(SocketAddr::from((Ipv6Addr::UNSPECIFIED, 0))) else {
        return false;
    };
    sock.connect(addr).is_ok()
}

#[allow(clippy::too_many_arguments)]
async fn dial_single_target(
    target: DialTarget,
    client_v4: Arc<P2pClient>,
    client_v6: Option<Arc<P2pClient>>,
    cloud_ctx: Option<Arc<DialCloudContext>>,
    trusted_meta: TrustedPeerMetaList,
    cloud_auth_rejected_flag: Arc<AtomicBool>,
    telemetry: Arc<DialAttemptTelemetry>,
    shared_stun: Arc<tokio::sync::OnceCell<DualStunResult>>,
    stun_probe_override: Option<Arc<Vec<SocketAddr>>>,
    initial_self_nat: Option<DualStunResult>,
    mut cancel_rx: tokio::sync::watch::Receiver<u64>,
    start_cancel_gen: u64,
) -> Option<ProbedCandidate> {
    let dial_started = Instant::now();
    let has_lan = !target.lan_addrs.is_empty();
    if has_lan {
        telemetry.attempted_lan.store(true, Ordering::Release);
    }
    let peer_nat = target.peer_nat_type;
    let initial_skip_v4 = peer_nat == NatType::Blocked
        || initial_self_nat.is_some_and(|s| s.nat_type.should_skip_ipv4_punch(peer_nat));
    let initial_one_sided_sym =
        initial_self_nat.is_some_and(|s| s.nat_type.is_one_sided_symmetric(peer_nat));
    let has_v6 = !target.ipv6_addrs.is_empty() && client_v6.is_some();
    let has_viable_v4 = target.stun_v4.is_some() && !initial_skip_v4;
    let has_any_direct = has_lan || has_v6 || has_viable_v4;

    let (lan_failed_tx, mut lan_failed_rx) = tokio::sync::watch::channel(false);
    let (wan_failed_tx, mut wan_failed_rx) = tokio::sync::watch::channel(false);
    let (direct_failed_tx, mut direct_failed_rx) = tokio::sync::watch::channel(false);
    let (tight_relay_tx, mut tight_relay_rx) = tokio::sync::watch::channel(initial_one_sided_sym);

    let lan_addrs = target.lan_addrs.clone();
    let c4_lan = Arc::clone(&client_v4);
    let c6_lan = client_v6.clone();
    let lan_fut = async move {
        if lan_addrs.is_empty() {
            let _ = lan_failed_tx.send(true);
            return None;
        }
        let mut set: tokio::task::JoinSet<Option<P2pConnection>> = tokio::task::JoinSet::new();
        for addr in lan_addrs.into_iter().take(6) {
            let c4_i = Arc::clone(&c4_lan);
            let c6_i = c6_lan.clone();
            set.spawn(async move {
                tokio::time::timeout(
                    Duration::from_millis(LAN_CONNECT_TIMEOUT_MS),
                    connect_via_client(addr, &c4_i, c6_i.as_deref()),
                )
                .await
                .ok()
                .flatten()
            });
        }
        while let Some(joined) = set.join_next().await {
            if let Ok(Some(conn)) = joined {
                set.abort_all();
                return Some((conn, "LAN", true, None));
            }
        }
        let _ = lan_failed_tx.send(true);
        None
    };

    let ipv6_addrs = target.ipv6_addrs.clone();
    let stun_v4 = target.stun_v4;
    let target_device_id = target.device_id;
    let target_signal_url = target.signal_base_url.clone();
    let c4_wan = Arc::clone(&client_v4);
    let c6_wan = client_v6.clone();
    let cloud_for_wan = cloud_ctx.clone();
    let auth_rej_for_wan = Arc::clone(&cloud_auth_rejected_flag);
    let telemetry_for_wan = Arc::clone(&telemetry);
    let shared_stun_wan = Arc::clone(&shared_stun);
    let stun_override_wan = stun_probe_override.clone();
    let wan_fut = async move {
        if ipv6_addrs.is_empty() && stun_v4.is_none() {
            let _ = wan_failed_tx.send(true);
            return None;
        }
        if has_lan {
            wait_flag_or_timeout(
                &mut lan_failed_rx,
                Duration::from_millis(P2P_LAN_HEADSTART_MS),
            )
            .await;
        }

        // Track A-1: IPv6 bidirectional hole-punching completely decoupled from `stun_v4`!
        let c6_v6 = c6_wan.clone();
        let cloud_for_v6 = cloud_for_wan.clone();
        let auth_rej_for_v6 = Arc::clone(&auth_rej_for_wan);
        let signal_url_for_v6 = target_signal_url.clone();
        let v6_fut = async move {
            if ipv6_addrs.is_empty() {
                return None;
            }
            let c6 = c6_v6?;
            let c6_port = c6.stun_mux().local_addr().ok().map(|a| a.port());
            let mut my_v6 = collect_local_punch_addrs(0, c6_port).1;
            let allow_test_local = cfg!(test)
                || cloud_for_v6.as_ref().is_some_and(|c| c.allow_dev);
            if allow_test_local
                && my_v6.is_empty()
                && ipv6_addrs.iter().any(|a| a.ip().is_loopback())
            {
                if let Some(port) = c6_port.filter(|&p| p != 0) {
                    my_v6.push(SocketAddr::new(IpAddr::V6(Ipv6Addr::LOCALHOST), port).to_string());
                }
            }

            let can_v6_punch = !my_v6.is_empty()
                && !auth_rej_for_v6.load(Ordering::Acquire)
                && target_device_id.is_some()
                && signal_url_for_v6.is_some()
                && cloud_for_v6.is_some();

            if can_v6_punch {
                let target_id = target_device_id.unwrap();
                let sig_url = signal_url_for_v6.unwrap();
                let cctx = cloud_for_v6.unwrap();
                let passport = Zeroizing::new((*cctx.passport).clone());
                let known_nat = initial_self_nat.map_or(NatType::Unknown, |s| s.nat_type);
                let my_v6_for_req = my_v6.clone();
                let auth_rej_bg = Arc::clone(&auth_rej_for_v6);
                // Fire `/punch` with `my_v6` asynchronously without blocking on `stun_v4`!
                let punch_req_handle = tokio::task::spawn_blocking(move || {
                    if let Ok(node_client) =
                        RelayNodeClient::new_with_timeout(&sig_url, HUB_CLIENT_SHORT_TIMEOUT)
                    {
                        if let Err(err) = node_client.request_punch(
                            &passport,
                            &target_id,
                            &[],
                            &my_v6_for_req,
                            None,
                            known_nat,
                        ) {
                            if err.is_unauthorized() {
                                auth_rej_bg.store(true, Ordering::Release);
                            }
                        }
                    }
                });
                let burst_targets = ipv6_addrs.clone();
                let c6_mux = c6.stun_mux().clone();
                let lan_key = cctx.lan_discovery_key;
                let self_id = cctx.self_device_id;
                let burst_handle = tokio::spawn(async move {
                    if let Some(key) = lan_key {
                        if self_id != [0_u8; 16] {
                            c6_mux
                                .send_punch_burst_v2(&burst_targets, &key, &self_id, &target_id)
                                .await;
                        } else {
                            c6_mux.send_punch_burst(&burst_targets).await;
                        }
                    } else {
                        c6_mux.send_punch_burst(&burst_targets).await;
                    }
                });

                tokio::time::sleep(Duration::from_millis(IPV6_PUNCH_DIAL_DELAY_MS)).await;
                let mut connected = None;
                for attempt in 0..2 {
                    if attempt == 1 {
                        if let Some(key) = lan_key.filter(|_| self_id != [0_u8; 16]) {
                            c6.stun_mux()
                                .send_punch_once_v2(&ipv6_addrs, &key, &self_id, &target_id)
                                .await;
                        } else {
                            c6.stun_mux().send_punch_once(&ipv6_addrs).await;
                        }
                    }
                    if let Some(conn) = connect_any_v6(
                        &c6,
                        &ipv6_addrs,
                        Duration::from_millis(IPV6_PUNCH_CONNECT_TIMEOUT_MS),
                    )
                    .await
                    {
                        connected = Some(conn);
                        break;
                    }
                    if attempt == 1 {
                        break;
                    }
                    tokio::time::sleep(Duration::from_millis(IPV6_PUNCH_RETRY_DELAY_MS)).await;
                }
                burst_handle.abort();
                drop(punch_req_handle);
                connected.map(|conn| (conn, "IPv6", false, None))
            } else {
                let routable_v6: Vec<SocketAddr> = if my_v6.is_empty() {
                    ipv6_addrs
                        .iter()
                        .copied()
                        .filter(|&a| has_local_ipv6_udp_route(a))
                        .collect()
                } else {
                    ipv6_addrs
                };
                if routable_v6.is_empty() {
                    return None;
                }
                connect_any_v6(
                    &c6,
                    &routable_v6,
                    Duration::from_millis(IPV6_DIRECT_CONNECT_TIMEOUT_MS),
                )
                .await
                .map(|conn| (conn, "IPv6", false, None))
            }
        };

        // Track A-2: Dual-IP pure-IPv4 STUN + Refined NAT Decision Matrix + Authenticated CNHP v2 + prflx.
        let punch_fut = async move {
            let (target_id, pc_v4) = stun_v4?;
            let sig_url = target_signal_url?;
            let cctx = cloud_for_wan?;
            if auth_rej_for_wan.load(Ordering::Acquire) {
                return None;
            }
            if peer_nat == NatType::Blocked {
                telemetry_for_wan
                    .stun_probe_failed
                    .store(true, Ordering::Release);
                return None;
            }
            if let Some(cached) = initial_self_nat {
                if cached.nat_type.should_skip_ipv4_punch(peer_nat) {
                    if cached.nat_type == NatType::Blocked {
                        telemetry_for_wan
                            .stun_probe_failed
                            .store(true, Ordering::Release);
                    } else {
                        telemetry_for_wan
                            .skipped_symmetric_nat
                            .store(true, Ordering::Release);
                    }
                    return None;
                }
            }

            // Probe dual-IP pure-IPv4 STUN at most ONCE per election on this exact QUIC UDP socket.
            let dual_stun = *shared_stun_wan
                .get_or_init(|| async {
                    if let Some(cached) = initial_self_nat {
                        return cached;
                    }
                    let stun_addrs = resolve_mobile_stun_addrs(
                        Some(&cctx.relay_map),
                        cctx.allow_dev,
                        stun_override_wan.as_deref().map(Vec::as_slice),
                    )
                    .await;
                    if stun_addrs.is_empty() {
                        return DualStunResult {
                            public_ipv4: None,
                            nat_type: NatType::Unknown,
                        };
                    }
                    c4_wan
                        .stun_mux()
                        .probe_dual_ipv4_nat(
                            &stun_addrs,
                            Duration::from_millis(DUAL_STUN_TOTAL_TIMEOUT_MS),
                        )
                        .await
                })
                .await;

            if dual_stun.public_ipv4.is_none() {
                telemetry_for_wan
                    .stun_probe_failed
                    .store(true, Ordering::Release);
            }
            if dual_stun.nat_type.should_skip_ipv4_punch(peer_nat) {
                if dual_stun.nat_type == NatType::Symmetric {
                    telemetry_for_wan
                        .skipped_symmetric_nat
                        .store(true, Ordering::Release);
                }
                // If IPv6 is still running in parallel (e.g. cold STUN cache on 5G CGNAT),
                // tighten the Tier-4 relay headstart from 1200ms down to 400ms (§4.2(1)).
                let _ = tight_relay_tx.send(true);
                return None;
            }
            if dual_stun.nat_type.is_one_sided_symmetric(peer_nat) {
                let _ = tight_relay_tx.send(true);
            }
            if auth_rej_for_wan.load(Ordering::Acquire) {
                return None;
            }

            let allow_test_local = cfg!(test) || cctx.allow_dev;
            // Arm authenticated `CNHP` v2 `prflx` listener BEFORE calling `/punch` so the peer's
            // first returning punch packet from a Symmetric NAT port is captured cleanly!
            let prflx_slot = cctx
                .lan_discovery_key
                .filter(|_| cctx.self_device_id != [0_u8; 16])
                .map(|key| {
                    c4_wan.stun_mux().register_prflx_listener(
                        key,
                        target_id,
                        cctx.self_device_id,
                        allow_test_local,
                    )
                });
            let (mut prflx_guard_inner, mut prflx_rx) = match prflx_slot {
                Some((g, rx)) => (Some(g), Some(rx)),
                None => (None, None),
            };

            // Pre-open mobile's outbound NAT pinhole toward `pc_v4` BEFORE `POST /api/v1/ime/punch`
            // reaches the PC so that under an Address-Restricted Cone NAT against a Symmetric PC,
            // the PC's first returning `CNHP` v2 packet (from its new Symmetric port) is admitted
            // instead of dropped while the HTTP `/punch` response is still in flight.
            let pre_targets = [pc_v4];
            if let Some(key) = cctx
                .lan_discovery_key
                .filter(|_| cctx.self_device_id != [0_u8; 16])
            {
                c4_wan
                    .stun_mux()
                    .send_punch_once_v2(&pre_targets, &key, &cctx.self_device_id, &target_id)
                    .await;
            } else {
                c4_wan.stun_mux().send_punch_once(&pre_targets).await;
            }

            let v4_port = c4_wan
                .stun_mux()
                .local_addr()
                .ok()
                .map(|a| a.port())
                .unwrap_or(0);
            let v6_port = c6_wan
                .as_ref()
                .and_then(|c6| c6.stun_mux().local_addr().ok().map(|a| a.port()));
            let (my_lan, my_v6) = collect_local_punch_addrs(v4_port, v6_port);
            let public_v4_str = dual_stun.public_ipv4.map(|a| a.to_string());
            let passport_req = Zeroizing::new((*cctx.passport).clone());
            let sig_url_req = sig_url.clone();
            let self_nat = dual_stun.nat_type;
            let punch_res = tokio::task::spawn_blocking(move || {
                let node_client =
                    RelayNodeClient::new_with_timeout(&sig_url_req, HUB_CLIENT_SHORT_TIMEOUT)?;
                node_client.request_punch(
                    &passport_req,
                    &target_id,
                    &my_lan,
                    &my_v6,
                    public_v4_str.as_deref(),
                    self_nat,
                )
            })
            .await
            .ok()?;
            let ack = match punch_res {
                Ok(ack) => ack,
                Err(err) => {
                    if err.is_unauthorized() {
                        auth_rej_for_wan.store(true, Ordering::Release);
                    }
                    return None;
                }
            };
            if self_nat.should_skip_ipv4_punch(ack.target_nat_type) {
                telemetry_for_wan
                    .skipped_symmetric_nat
                    .store(true, Ordering::Release);
                let _ = tight_relay_tx.send(true);
                return None;
            }
            if self_nat.is_one_sided_symmetric(ack.target_nat_type) {
                let _ = tight_relay_tx.send(true);
            }

            telemetry_for_wan
                .attempted_punch
                .store(true, Ordering::Release);

            // Spawn authenticated `CNHP` v2 burst (falling back to v1 only if no lan_discovery_key).
            let burst_mux = c4_wan.stun_mux().clone();
            let burst_key = cctx.lan_discovery_key;
            let burst_self_id = cctx.self_device_id;
            let burst_handle = tokio::spawn(async move {
                let targets = [pc_v4];
                if let Some(key) = burst_key {
                    if burst_self_id != [0_u8; 16] {
                        burst_mux
                            .send_punch_burst_v2(&targets, &key, &burst_self_id, &target_id)
                            .await;
                    } else {
                        burst_mux.send_punch_burst(&targets).await;
                    }
                } else {
                    burst_mux.send_punch_burst(&targets).await;
                }
            });

            // Concurrently race `pc_v4` (after `PUNCH_DIAL_DELAY_MS`) AND up to 4 verified `prflx`
            // observed source ports emitted by `stun_mux` on constant-time HMAC-SHA-384 match!
            let mut dial_set: tokio::task::JoinSet<Option<P2pConnection>> =
                tokio::task::JoinSet::new();
            let mut dialed_addrs: HashSet<SocketAddr> = HashSet::new();
            dialed_addrs.insert(pc_v4);
            {
                let c4_primary = Arc::clone(&c4_wan);
                dial_set.spawn(async move {
                    tokio::time::sleep(Duration::from_millis(PUNCH_DIAL_DELAY_MS)).await;
                    tokio::time::timeout(
                        Duration::from_millis(PUNCH_CONNECT_TIMEOUT_MS),
                        c4_primary.connect(pc_v4),
                    )
                    .await
                    .ok()
                    .and_then(Result::ok)
                });
            }
            let mut prflx_spawned = 0_usize;
            let mut winner_conn: Option<P2pConnection> = None;
            let prflx_deadline = Instant::now() + Duration::from_millis(PUNCH_PRFLX_LISTEN_WINDOW_MS);

            loop {
                let prflx_active = prflx_rx.is_some();
                if dial_set.is_empty() && !prflx_active {
                    break;
                }
                tokio::select! {
                    biased;
                    joined = dial_set.join_next(), if !dial_set.is_empty() => {
                        match joined {
                            Some(Ok(Some(conn))) => {
                                winner_conn = Some(conn);
                                break;
                            }
                            Some(_) => {
                                if dial_set.is_empty() && prflx_rx.is_none() {
                                    break;
                                }
                            }
                            None => break,
                        }
                    }
                    maybe_prflx = async {
                        match prflx_rx.as_mut() {
                            Some(rx) => rx.recv().await,
                            None => std::future::pending().await,
                        }
                    }, if prflx_active => {
                        match maybe_prflx {
                            Some(prflx_addr) => {
                                if prflx_spawned < MAX_PRFLX_CANDIDATES
                                    && dialed_addrs.insert(prflx_addr)
                                {
                                    prflx_spawned += 1;
                                    let c4_p = Arc::clone(&c4_wan);
                                    dial_set.spawn(async move {
                                        tokio::time::timeout(
                                            Duration::from_millis(PUNCH_CONNECT_TIMEOUT_MS),
                                            c4_p.connect(prflx_addr),
                                        )
                                        .await
                                        .ok()
                                        .and_then(Result::ok)
                                    });
                                }
                            }
                            None => {
                                prflx_rx = None;
                                prflx_guard_inner = None;
                                if dial_set.is_empty() {
                                    break;
                                }
                            }
                        }
                    }
                    _ = tokio::time::sleep_until(tokio::time::Instant::from_std(prflx_deadline)), if prflx_active => {
                        prflx_rx = None;
                        prflx_guard_inner = None;
                        if dial_set.is_empty() {
                            break;
                        }
                    }
                }
            }
            drop(prflx_guard_inner);
            dial_set.abort_all();
            burst_handle.abort();
            winner_conn.map(|conn| (conn, "STUN", false, None))
        };

        let wan_res = race_two_tagged(v6_fut, punch_fut).await;
        if wan_res.is_none() {
            let _ = wan_failed_tx.send(true);
        }
        wan_res
    };

    let direct_fut = async move {
        let res = race_two_tagged(lan_fut, wan_fut).await;
        if res.is_none() {
            let _ = direct_failed_tx.send(true);
        }
        res
    };

    let relay_target = target.relay_target;
    let relay_signal_url = target.signal_base_url.clone();
    let c4_relay = Arc::clone(&client_v4);
    let cloud_for_relay = cloud_ctx.clone();
    let auth_rej_for_relay = Arc::clone(&cloud_auth_rejected_flag);
    let telemetry_for_relay = Arc::clone(&telemetry);
    let cancel_rx_relay = cancel_rx.clone();
    let relay_fut = async move {
        let target_id = relay_target?;
        let sig_url = relay_signal_url?;
        let cctx = cloud_for_relay?;
        if has_any_direct {
            let initial_ms = if !has_v6 && !has_viable_v4 {
                // Only LAN exists (e.g. double-symmetric or blocked WAN with PC's LAN IP present):
                // give LAN its 150ms headstart, then cut to relay immediately instead of waiting 1200ms!
                P2P_LAN_HEADSTART_MS
            } else if initial_one_sided_sym || (initial_skip_v4 && has_v6) {
                P2P_TIGHT_RELAY_HEADSTART_MS
            } else {
                P2P_RELAY_HEADSTART_MS
            };
            let mut deadline = dial_started + Duration::from_millis(initial_ms);
            loop {
                if *direct_failed_rx.borrow() {
                    break;
                }
                if *wan_failed_rx.borrow() {
                    // All WAN direct paths (IPv6 + IPv4 STUN/punch) have concluded impossible:
                    // cap remaining wait to the 150ms LAN headstart (or cut over immediately if
                    // elapsed or no LAN exists) instead of stalling on a 3s unreachable LAN IP!
                    let wan_done_cap = if has_lan {
                        dial_started + Duration::from_millis(P2P_LAN_HEADSTART_MS)
                    } else {
                        dial_started
                    };
                    if wan_done_cap < deadline {
                        deadline = wan_done_cap;
                    }
                }
                if *tight_relay_rx.borrow() {
                    let tight = dial_started + Duration::from_millis(P2P_TIGHT_RELAY_HEADSTART_MS);
                    if tight < deadline {
                        deadline = tight;
                    }
                }
                let now = Instant::now();
                if now >= deadline {
                    break;
                }
                let wait = deadline.saturating_duration_since(now);
                tokio::select! {
                    biased;
                    _ = direct_failed_rx.changed() => {
                        if *direct_failed_rx.borrow() {
                            break;
                        }
                    }
                    _ = wan_failed_rx.changed(), if !*wan_failed_rx.borrow() => {}
                    res = tight_relay_rx.changed(), if !*tight_relay_rx.borrow() => {
                        if res.is_err() {
                            let _ = tokio::time::timeout(wait, direct_failed_rx.changed()).await;
                        }
                    }
                    _ = tokio::time::sleep(wait) => break,
                }
            }
        }
        if *cancel_rx_relay.borrow() != start_cancel_gen
            || auth_rej_for_relay.load(Ordering::Acquire)
        {
            return None;
        }
        let passport = Zeroizing::new((*cctx.passport).clone());
        let target_uuid = format_uuid(&target_id);
        let open_res = {
            let mut cancel_rx_open = cancel_rx_relay.clone();
            tokio::select! {
                biased;
                _ = wait_cancel_gen(&mut cancel_rx_open, start_cancel_gen) => return None,
                res = open_relay_reusable_async(
                    &sig_url,
                    &passport,
                    &target_uuid,
                    RELAY_OPEN_TIMEOUT,
                ) => res,
            }
        };
        let PreparedRelayOpen {
            response: resp,
            reusable,
        } = match open_res {
            Ok(prepared) => prepared,
            Err(err) => {
                if err.is_unauthorized() {
                    auth_rej_for_relay.store(true, Ordering::Release);
                } else {
                    telemetry_for_relay
                        .relay_unreachable
                        .store(true, Ordering::Release);
                }
                return None;
            }
        };
        if *cancel_rx_relay.borrow() != start_cancel_gen
            || auth_rej_for_relay.load(Ordering::Acquire)
        {
            return None;
        }
        // Strictly resolve WSS target from ClientKey-verified `RelayMap[resp.relay_id]` + `ws_path`!
        let Ok((ws_base_url, validated_ws_path)) = cctx.relay_map.resolve_relay_ws_target(
            resp.relay_id.trim(),
            resp.session_id.trim(),
            resp.ws_path.trim(),
        ) else {
            telemetry_for_relay
                .relay_unreachable
                .store(true, Ordering::Release);
            return None;
        };
        let mut ws = match RelayWsConn::connect_reusing_or_dial(
            reusable,
            ws_base_url,
            &validated_ws_path,
            &passport,
            RELAY_CONNECT_TIMEOUT,
        )
        .await
        {
            Ok(ws) => ws,
            Err(err) => {
                if err.auth_reject_kind().is_some() {
                    auth_rej_for_relay.store(true, Ordering::Release);
                } else {
                    telemetry_for_relay
                        .relay_unreachable
                        .store(true, Ordering::Release);
                }
                return None;
            }
        };
        if let Err(err) = ws
            .wait_ready(RELAY_WAIT_READY_TIMEOUT.min(RELAY_READY_TIMEOUT))
            .await
        {
            if err.auth_reject_kind().is_some() {
                auth_rej_for_relay.store(true, Ordering::Release);
            } else if matches!(err, RelayError::ReadyTimeout) {
                telemetry_for_relay
                    .relay_pair_timeout
                    .store(true, Ordering::Release);
            } else {
                telemetry_for_relay
                    .relay_unreachable
                    .store(true, Ordering::Release);
            }
            return None;
        }
        if *cancel_rx_relay.borrow() != start_cancel_gen
            || auth_rej_for_relay.load(Ordering::Acquire)
        {
            return None;
        }
        let slot = c4_relay.stun_mux().allocate_relay_slot().ok()?;
        let virtual_addr = slot.virtual_addr();
        let (relay_cancel_tx, relay_cancel_rx) = tokio::sync::watch::channel(false);
        let mux = c4_relay.stun_mux().clone();
        let bridge_handle = spawn_relay_bridge(mux.clone(), slot, ws, relay_cancel_rx);
        let relay_guard = ActiveRelayResources {
            cancel_tx: relay_cancel_tx,
            bridge_handle,
            mux,
            virtual_addr,
            closed: false,
        };
        let conn = c4_relay.connect(virtual_addr).await.ok()?;
        Some((conn, "RELAY", false, Some(relay_guard)))
    };

    let (conn, channel, is_lan, mut relay_guard) = tokio::select! {
        _ = wait_cancel_gen(&mut cancel_rx, start_cancel_gen) => return None,
        res = race_two_tagged(direct_fut, relay_fut) => res?,
    };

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

    let probe_res = tokio::select! {
        _ = wait_cancel_gen(&mut cancel_rx, start_cancel_gen) => {
            conn.close(0u32.into(), b"wakeup-cancelled");
            if let Some(mut relay) = relay_guard.take() {
                relay.shutdown();
            }
            return None;
        }
        res = probe_peer_rtt(&conn, Duration::from_millis(PROBE_PING_TIMEOUT_MS)) => res,
    };
    let (
        rtt_ms,
        device_name,
        infer_benchmark_ms,
        on_ac_power,
        has_neural,
        clipboard_sync_enabled,
        peer_max_rank_candidate_chars,
    ) = match probe_res {
        Ok((rtt, pong)) => {
            let clean_name = sanitize_device_name(&pong.device_name)
                .ok()
                .filter(|s| !s.is_empty())
                .unwrap_or(fallback_name);
            let local_cap = MAX_RANK_CANDIDATE_CHARS.max(LEGACY_PEER_MAX_RANK_CANDIDATE_CHARS);
            let peer_max_chars = pong
                .max_rank_candidate_chars
                .map(usize::from)
                .unwrap_or(LEGACY_PEER_MAX_RANK_CANDIDATE_CHARS)
                .clamp(LEGACY_PEER_MAX_RANK_CANDIDATE_CHARS, local_cap);
            (
                rtt,
                clean_name,
                pong.infer_benchmark_ms.clamp(1, 200),
                pong.on_ac_power,
                pong.has_neural,
                pong.clipboard_sync_enabled,
                peer_max_chars,
            )
        }
        Err(_) => {
            let est_rtt = u32::try_from(conn.rtt().as_millis()).unwrap_or(10);
            (
                est_rtt,
                fallback_name,
                target.fallback_infer_ms.clamp(1, 200),
                target.fallback_on_ac,
                true,
                false,
                LEGACY_PEER_MAX_RANK_CANDIDATE_CHARS,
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
    Some(ProbedCandidate {
        conn,
        probe,
        info,
        peer_max_rank_candidate_chars,
        relay: relay_guard,
        telemetry,
        signal_base_url: target.signal_base_url,
    })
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
            biased;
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

fn rank_cloud_compute_candidates(peers: &[MergedCloudPeer]) -> Vec<MergedCloudPeer> {
    let mut compute_peers: Vec<MergedCloudPeer> = peers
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
    results.sort_by_key(|r| (r.info.channel == "RELAY", !r.info.is_lan));
    let probes: Vec<ComputePeerProbe> = results.iter().map(|r| r.probe.clone()).collect();
    let winner_idx = select_best_compute_peer(&probes)
        .and_then(|best_id| results.iter().position(|r| r.probe.device_id == best_id))
        .unwrap_or_else(|| {
            results
                .iter()
                .enumerate()
                .min_by_key(|(_, r)| {
                    (
                        r.probe.effective_ms(),
                        r.probe.quic_rtt_ms,
                        r.info.channel == "RELAY",
                        !r.info.is_lan,
                    )
                })
                .map_or(0, |(idx, _)| idx)
        });
    let winner = results.swap_remove(winner_idx);
    close_probed_candidates(results, b"not-selected");
    Some(winner)
}

/// Merges ephemeral cloud `/peers` snapshots strictly against our locally verified `PeerDirectory`
/// and locally QR-paired peers (cloud nodes NEVER supply pubkeys or inject unknown devices!).
fn merge_cloud_online_with_verified_peers(
    self_device_id: [u8; 16],
    online_from_nodes: &[(String, String, i32, Vec<CloudOnlinePeer>)],
    verified_dir_peers: &[TrustedPeer],
    local_trusted_meta: &[([u8; SHA384_BYTES], [u8; 16], String)],
    revoked_peer_ids: &HashSet<[u8; 16]>,
    revoked_pubkey_sha384: &HashSet<[u8; SHA384_BYTES]>,
) -> Vec<MergedCloudPeer> {
    // Pick the freshest online presence across all queried cloud nodes per `device_id`.
    let mut best_by_id: HashMap<[u8; 16], (&CloudOnlinePeer, &str, &str, i32)> = HashMap::new();
    for (node_id, sig_url, priority, peers) in online_from_nodes {
        for p in peers {
            if self_device_id != [0_u8; 16] && p.device_id == self_device_id {
                continue;
            }
            if revoked_peer_ids.contains(&p.device_id) {
                continue;
            }
            let replace = match best_by_id.get(&p.device_id) {
                None => true,
                Some((cur, _, _, cur_prio)) => {
                    (p.updated_at.as_str(), p.signal_ready, *priority)
                        > (cur.updated_at.as_str(), cur.signal_ready, *cur_prio)
                }
            };
            if replace {
                best_by_id.insert(p.device_id, (p, node_id.as_str(), sig_url.as_str(), *priority));
            }
        }
    }

    let mut out = Vec::new();
    for (dev_id, (online, _node_id, sig_url, _)) in best_by_id {
        if let Some(dir_peer) = verified_dir_peers.iter().find(|p| p.device_id == dev_id) {
            if dir_peer.validate().is_err()
                || revoked_peer_ids.contains(&dir_peer.device_id)
                || dir_peer
                    .pubkey_sha384
                    .as_slice()
                    .try_into()
                    .ok()
                    .is_some_and(|fp: [u8; SHA384_BYTES]| revoked_pubkey_sha384.contains(&fp))
            {
                continue;
            }
            out.push(MergedCloudPeer {
                device_id: dev_id,
                device_name: dir_peer.device_name.clone(),
                can_serve_compute: dir_peer.can_serve_compute,
                online: online.signal_ready,
                lan_addrs: online.lan_addrs.clone(),
                ipv6_addrs: online.ipv6_addrs.clone(),
                stun_ipv4: online.stun_ipv4.clone(),
                nat_type: online.nat_type,
                infer_benchmark_ms: online.infer_benchmark_ms,
                on_ac_power: online.on_ac_power,
                signal_base_url: sig_url.to_owned(),
            });
        } else if let Some((_, _, local_name)) =
            local_trusted_meta.iter().find(|(_, id, _)| *id == dev_id)
        {
            // Also allow locally QR-paired compute PCs that are online on the same Hub account.
            out.push(MergedCloudPeer {
                device_id: dev_id,
                device_name: local_name.clone(),
                can_serve_compute: true,
                online: online.signal_ready,
                lan_addrs: online.lan_addrs.clone(),
                ipv6_addrs: online.ipv6_addrs.clone(),
                stun_ipv4: online.stun_ipv4.clone(),
                nat_type: online.nat_type,
                infer_benchmark_ms: online.infer_benchmark_ms,
                on_ac_power: online.on_ac_power,
                signal_base_url: sig_url.to_owned(),
            });
        }
    }
    out
}

/// Builds up to `MAX_CONCURRENT_PROBE_PEERS` (3) dial targets merging L0 LAN discoveries,
/// ML-DSA-87-authenticated cached LAN addresses, mDNS/QR LAN addresses, and online cloud peers.
fn build_dial_targets(
    primary_lan: Option<SocketAddr>,
    extra_lan: &[SocketAddr],
    cached_lan_addrs: &[CachedLanPeerAddrs],
    l0_discovered_lan: &HashMap<[u8; 16], Vec<SocketAddr>>,
    cloud_peers: Option<&[MergedCloudPeer]>,
    cloud_relay_available: bool,
) -> Vec<DialTarget> {
    let primary_lan = primary_lan.filter(|a| !is_virtual_relay_addr(*a));
    let mut targets: Vec<DialTarget> = Vec::new();
    let mut seen_lan: HashSet<SocketAddr> = HashSet::new();
    let mut seen_dev_ids: HashSet<[u8; 16]> = HashSet::new();
    let mut primary_added = primary_lan.is_none();

    let ranked = cloud_peers
        .map(rank_cloud_compute_candidates)
        .unwrap_or_default();
    let mut hub_targets: Vec<DialTarget> = Vec::with_capacity(ranked.len());
    for entry in ranked {
        let mut lan: Vec<SocketAddr> = Vec::new();
        // Priority inside LAN: fresh L0 UDP probe > authenticated LAN cache > cloud-reported LAN.
        if let Some(probed) = l0_discovered_lan.get(&entry.device_id) {
            for &a in probed {
                if a.port() != 0 && !is_virtual_relay_addr(a) && !lan.contains(&a) {
                    lan.push(a);
                }
            }
        }
        if let Some(cached) = cached_lan_addrs
            .iter()
            .find(|c| c.device_id == entry.device_id)
        {
            for raw in &cached.addrs {
                if let Ok(a) = raw.parse::<SocketAddr>() {
                    if a.port() != 0 && !is_virtual_relay_addr(a) && !lan.contains(&a) {
                        lan.push(a);
                    }
                }
            }
        }
        for raw in &entry.lan_addrs {
            if let Ok(a) = raw.parse::<SocketAddr>() {
                if a.port() != 0 && !is_virtual_relay_addr(a) && !lan.contains(&a) {
                    lan.push(a);
                }
            }
        }
        let v6: Vec<SocketAddr> = entry
            .ipv6_addrs
            .iter()
            .filter_map(|s| s.parse::<SocketAddr>().ok())
            .filter(|a| a.is_ipv6() && a.port() != 0 && !is_virtual_relay_addr(*a))
            .collect();
        let stun = entry
            .stun_ipv4
            .as_deref()
            .and_then(|s| s.trim().parse::<SocketAddr>().ok())
            .filter(|a| a.is_ipv4() && a.port() != 0 && !is_virtual_relay_addr(*a))
            .map(|a| (entry.device_id, a));
        let relay_target = (cloud_relay_available
            && entry.device_id != [0_u8; 16]
            && !entry.signal_base_url.is_empty())
        .then_some(entry.device_id);
        if lan.is_empty() && v6.is_empty() && stun.is_none() && relay_target.is_none() {
            continue;
        }
        seen_dev_ids.insert(entry.device_id);
        hub_targets.push(DialTarget {
            device_id: Some(entry.device_id),
            relay_target,
            signal_base_url: (!entry.signal_base_url.is_empty())
                .then_some(entry.signal_base_url.clone()),
            peer_nat_type: entry.nat_type,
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

    // 1. If `primary_lan` matches an online cloud peer, merge and prioritize it first.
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

    // 2. Give online cloud peers guaranteed slots (reserving at most 1 slot for unmatched primary_lan).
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

    // 3. Add L0-discovered or cached LAN-only targets for offline-cloud Hub compute peers.
    for (&dev_id, addrs) in l0_discovered_lan {
        if targets.len() + usize::from(!primary_added) >= MAX_CONCURRENT_PROBE_PEERS {
            break;
        }
        if seen_dev_ids.contains(&dev_id) {
            continue;
        }
        let fresh: Vec<SocketAddr> = addrs
            .iter()
            .copied()
            .filter(|a| a.port() != 0 && !is_virtual_relay_addr(*a) && seen_lan.insert(*a))
            .collect();
        if !fresh.is_empty() {
            seen_dev_ids.insert(dev_id);
            targets.push(DialTarget {
                device_id: Some(dev_id),
                relay_target: None,
                signal_base_url: None,
                peer_nat_type: NatType::Unknown,
                fallback_name: "PC".to_owned(),
                lan_addrs: fresh,
                ipv6_addrs: Vec::new(),
                stun_v4: None,
                fallback_infer_ms: 4,
                fallback_on_ac: true,
            });
        }
    }
    for entry in cached_lan_addrs {
        if targets.len() + usize::from(!primary_added) >= MAX_CONCURRENT_PROBE_PEERS {
            break;
        }
        if seen_dev_ids.contains(&entry.device_id) {
            continue;
        }
        let cached: Vec<SocketAddr> = entry
            .addrs
            .iter()
            .filter_map(|s| s.parse::<SocketAddr>().ok())
            .filter(|a| a.port() != 0 && !is_virtual_relay_addr(*a) && seen_lan.insert(*a))
            .collect();
        if !cached.is_empty() {
            seen_dev_ids.insert(entry.device_id);
            targets.push(DialTarget {
                device_id: Some(entry.device_id),
                relay_target: None,
                signal_base_url: None,
                peer_nat_type: NatType::Unknown,
                fallback_name: "PC".to_owned(),
                lan_addrs: cached,
                ipv6_addrs: Vec::new(),
                stun_v4: None,
                fallback_infer_ms: 4,
                fallback_on_ac: true,
            });
        }
    }

    // 4. Add unmatched `primary_lan` (supports offline QR-paired PCs; never uses relay).
    if let Some(p_addr) = primary_lan {
        if !primary_added && targets.len() < MAX_CONCURRENT_PROBE_PEERS && seen_lan.insert(p_addr) {
            targets.push(DialTarget {
                device_id: None,
                relay_target: None,
                signal_base_url: None,
                peer_nat_type: NatType::Unknown,
                fallback_name: "PC".to_owned(),
                lan_addrs: vec![p_addr],
                ipv6_addrs: Vec::new(),
                stun_v4: None,
                fallback_infer_ms: 4,
                fallback_on_ac: true,
            });
        }
    }

    // 5. Fill any remaining slots with deduplicated `extra_lan` candidates.
    for &addr in extra_lan {
        if targets.len() >= MAX_CONCURRENT_PROBE_PEERS {
            break;
        }
        if is_virtual_relay_addr(addr) {
            continue;
        }
        if seen_lan.insert(addr) {
            targets.push(DialTarget {
                device_id: None,
                relay_target: None,
                signal_base_url: None,
                peer_nat_type: NatType::Unknown,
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
    runtime: Option<Arc<tokio::runtime::Runtime>>,
    local_device_id: [u8; 16],
    local_device_id_hex: String,
    identity_seed: [u8; MLDSA87_SEED_BYTES],
    revoked_peer_ids: HashSet<[u8; 16]>,
    revoked_pubkey_sha384: HashSet<[u8; SHA384_BYTES]>,
    local_pinned_pubkeys: Vec<[u8; MLDSA87_PUBKEY_BYTES]>,
    local_trusted_meta: Vec<TrustedPeerMeta>,
    peer_directory_peers: Vec<TrustedPeer>,
    trust_state: Arc<Mutex<ServerTrustState>>,
    trusted_meta: TrustedPeerMetaList,
    client_v4: Arc<P2pClient>,
    client_v6: Option<Arc<P2pClient>>,
    peer_addr: Option<SocketAddr>,
    extra_lan_addrs: Vec<SocketAddr>,
    cached_lan_addrs: Vec<CachedLanPeerAddrs>,
    hub_base_url: String,
    hub_client: Option<HubClient>,
    client_keys: Arc<ClientKeySet>,
    fallback_relay_map_url: String,
    device_token: Option<[u8; DEVICE_TOKEN_BYTES]>,
    user_id: Option<[u8; 16]>,
    user_epoch: u64,
    dir_seq: u64,
    peer_directory_sha384: Option<Vec<u8>>,
    lan_discovery_key: Option<[u8; LAN_DISCOVERY_KEY_BYTES]>,
    passport: Option<Zeroizing<String>>,
    passport_expires_at_unix: i64,
    passport_refreshed_at_unix: i64,
    relay_map: Option<VerifiedRelayMap>,
    relay_map_envelope: Option<SignedEnvelope>,
    relay_map_seq: u64,
    relay_map_sha384: Option<Vec<u8>>,
    conn: Option<P2pConnection>,
    active_relay: Option<ActiveRelayResources>,
    active_peer: Option<ActivePeerInfoFfi>,
    peer_max_rank_candidate_chars: Option<usize>,
    active_relay_node_url: Option<String>,
    last_nat_type: NatType,
    self_stun_cache: Option<(Instant, DualStunResult)>,
    consecutive_timeouts: u32,
    consecutive_dial_failures: u32,
    last_election_at: Option<Instant>,
    cooldown_until: Option<Instant>,
    cached_cloud_peers: Option<(Instant, Vec<MergedCloudPeer>)>,
    last_direct_fail_reason: String,
    hub_unauthorized_token_sha384: Arc<Mutex<Option<String>>>,
    hub_credentials_update: Arc<Mutex<Option<Vec<u8>>>>,
    cancel_tx: Arc<tokio::sync::watch::Sender<u64>>,
    rank_cancel_tx: Arc<tokio::sync::watch::Sender<u64>>,
    pending_lua: Arc<Mutex<Option<PendingLuaProposalFfi>>>,
    clipboard_sync_enabled: Arc<AtomicBool>,
    incoming_clipboard: Arc<Mutex<Vec<ClipboardSyncItemFfi>>>,
    listener_task: Option<tokio::task::JoinHandle<()>>,
    datagram_rx_task: Option<tokio::task::JoinHandle<()>>,
    datagram_waiters: DatagramWaiterMap,
    #[cfg(test)]
    enable_l0_lan_probe_in_test: bool,
    #[cfg(test)]
    test_l0_probe_dest: Option<SocketAddr>,
}

impl MobileP2pState {
    fn rt(&self) -> Result<&tokio::runtime::Runtime, FfiError> {
        self.runtime
            .as_deref()
            .ok_or_else(|| FfiError::Engine("P2P runtime shut down".to_owned()))
    }

    fn rt_arc(&self) -> Result<Arc<tokio::runtime::Runtime>, FfiError> {
        self.runtime
            .as_ref()
            .map(Arc::clone)
            .ok_or_else(|| FfiError::Engine("P2P runtime shut down".to_owned()))
    }

    fn record_dial_failure(&mut self) {
        let idx =
            (self.consecutive_dial_failures as usize).min(P2P_COOLDOWN_BACKOFF_SECS.len() - 1);
        let secs = P2P_COOLDOWN_BACKOFF_SECS[idx];
        self.cooldown_until = Some(Instant::now() + Duration::from_secs(secs));
        self.consecutive_dial_failures = self.consecutive_dial_failures.saturating_add(1);
    }

    fn close_all_relay_slots(&self) {
        self.client_v4.stun_mux().close_all_relay_slots();
        if let Some(ref c6) = self.client_v6 {
            c6.stun_mux().close_all_relay_slots();
        }
    }

    fn close_active_conn(&mut self, reason: &[u8]) {
        if let Some(task) = self.listener_task.take() {
            task.abort();
        }
        if let Some(task) = self.datagram_rx_task.take() {
            task.abort();
        }
        if let Ok(mut map) = self.datagram_waiters.lock() {
            map.clear();
        }
        if let Some(conn) = self.conn.take() {
            conn.close(0u32.into(), reason);
        }
        if let Some(mut relay) = self.active_relay.take() {
            relay.shutdown();
        }
        self.active_peer = None;
        self.peer_max_rank_candidate_chars = None;
    }

    fn rebind_sockets(&mut self) {
        self.close_active_conn(b"network-changed");
        self.close_all_relay_slots();
        self.consecutive_timeouts = 0;
        self.self_stun_cache = None;
        self.last_nat_type = NatType::Unknown;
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

    /// Returns a live QUIC connection ONLY when the active path is verified to be direct
    /// (`LAN` / `IPv6` / `STUN`), has no attached relay bridge, and its remote socket IP
    /// is outside the virtual relay subnet (`198.18.0.0/15`). Never dials or opens a relay.
    fn live_direct_connection(&mut self) -> Option<P2pConnection> {
        let conn = self.conn.as_ref()?;
        if conn.close_reason().is_some() {
            self.close_active_conn(b"stale");
            return None;
        }
        let is_direct_label = self
            .active_peer
            .as_ref()
            .is_some_and(|p| matches!(p.channel.as_str(), "LAN" | "IPv6" | "STUN"));
        if !is_direct_label
            || self.active_relay.is_some()
            || is_virtual_relay_ip(conn.remote_address().ip())
        {
            return None;
        }
        Some(conn.clone())
    }

    fn rebuild_trust_state_from_peers(&mut self) {
        let mut pinned_pubkeys = self.local_pinned_pubkeys.clone();
        let mut trusted_meta = self.local_trusted_meta.clone();
        for peer in &self.peer_directory_peers {
            if peer.device_id == self.local_device_id || peer.validate().is_err() {
                continue;
            }
            let Ok(pk) = <[u8; MLDSA87_PUBKEY_BYTES]>::try_from(peer.mldsa87_pubkey.as_slice())
            else {
                continue;
            };
            let fp = sha384_bytes(&pk);
            if self.revoked_peer_ids.contains(&peer.device_id)
                || self.revoked_pubkey_sha384.contains(&fp)
            {
                continue;
            }
            let qr_conflict = self.local_trusted_meta.iter().any(|(mfp, mid, _)| {
                (*mid == peer.device_id && *mfp != fp) || (*mfp == fp && *mid != peer.device_id)
            });
            if qr_conflict {
                continue;
            }
            if !pinned_pubkeys.iter().any(|k| k == &pk) {
                pinned_pubkeys.push(pk);
            }
            if let Some((_, _, name_slot)) = trusted_meta
                .iter_mut()
                .find(|(mfp, mid, _)| *mfp == fp && *mid == peer.device_id)
            {
                if !peer.device_name.is_empty() {
                    *name_slot = peer.device_name.clone();
                }
            } else {
                trusted_meta.push((fp, peer.device_id, peer.device_name.clone()));
            }
        }

        let active_conn_revoked = if let Ok(mut guard) = self.trust_state.lock() {
            guard.pinned_pubkeys = pinned_pubkeys;
            self.conn.as_ref().is_some_and(|c| {
                extract_peer_mldsa87_pubkey(c)
                    .map(|pk| !guard.pinned_pubkeys.iter().any(|k| k == &pk))
                    .unwrap_or(true)
            })
        } else {
            false
        };
        let active_ids: HashSet<[u8; 16]> = trusted_meta.iter().map(|(_, id, _)| *id).collect();
        self.cached_lan_addrs
            .retain(|c| c.device_id != self.local_device_id && active_ids.contains(&c.device_id));
        self.trusted_meta = Arc::new(trusted_meta);
        if active_conn_revoked {
            self.close_active_conn(b"peer-revoked");
        }
    }

    fn emit_credentials_update(&self, update: &HubCredentialsUpdate) {
        if let Ok(mut slot) = self.hub_credentials_update.lock() {
            let mut combined = match slot.take() {
                Some(mut old_bytes) => {
                    let parsed = serde_json::from_slice::<HubCredentialsUpdate>(&old_bytes).ok();
                    old_bytes.zeroize();
                    parsed.unwrap_or_default()
                }
                None => HubCredentialsUpdate::default(),
            };
            combined.merge_from(update.clone());
            if let Ok(bytes) = serde_json::to_vec(&combined) {
                *slot = Some(bytes);
            }
        }
    }

    fn ensure_relay_map(&mut self) -> Option<VerifiedRelayMap> {
        if let Some(ref rm) = self.relay_map {
            return Some(rm.clone());
        }
        let allow_dev = is_dev_loopback_hub_url(&self.hub_base_url);
        let dummy = DeviceCredentialsBlob {
            version: 1,
            device_id: self.local_device_id,
            mldsa87_seed: [0_u8; MLDSA87_SEED_BYTES],
            device_token: None,
            hub_base_url: self.hub_base_url.clone(),
            trusted_peers: Vec::new(),
            mdns_secret: None,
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
            relay_map_envelope: self.relay_map_envelope.clone(),
            relay_map_seq: self.relay_map_seq,
            relay_map_sha384: self.relay_map_sha384.clone(),
            cached_lan_addrs: Vec::new(),
        };
        if let Ok(rm) = load_active_relay_map(&dummy, &self.client_keys, allow_dev) {
            self.relay_map = Some(rm.clone());
            return Some(rm);
        }
        None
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
        self.passport = None;
        self.passport_expires_at_unix = 0;
        self.passport_refreshed_at_unix = 0;
        if let Some(ref mut key) = self.lan_discovery_key {
            key.zeroize();
        }
        self.lan_discovery_key = None;
        self.user_id = None;
        self.user_epoch = 0;
        self.dir_seq = 0;
        self.peer_directory_sha384 = None;
        self.peer_directory_peers.clear();
        self.cached_cloud_peers = None;
        self.active_relay_node_url = None;

        let local_pinned = self.local_pinned_pubkeys.clone();
        let local_meta = self.local_trusted_meta.clone();
        let active_is_relay = self.active_relay.is_some()
            || self
                .active_peer
                .as_ref()
                .is_some_and(|p| p.channel == "RELAY");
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
        let local_ids: HashSet<[u8; 16]> =
            self.local_trusted_meta.iter().map(|(_, id, _)| *id).collect();
        self.cached_lan_addrs
            .retain(|c| c.device_id != self.local_device_id && local_ids.contains(&c.device_id));
        self.trusted_meta = Arc::new(local_meta);
        if active_conn_revoked || active_is_relay {
            self.close_active_conn(b"hub-revoked");
        }
    }

    fn apply_passport_refresh_response(
        &mut self,
        raw_token: &[u8; DEVICE_TOKEN_BYTES],
        resp: ime_p2p_quic::PassportRefreshResult,
    ) -> bool {
        // Build a temporary credentials view to apply anti-rollback & self-revocation checks.
        let mut temp = DeviceCredentialsBlob {
            version: 1,
            device_id: self.local_device_id,
            mldsa87_seed: [0_u8; MLDSA87_SEED_BYTES],
            device_token: self.device_token,
            hub_base_url: self.hub_base_url.clone(),
            trusted_peers: self.peer_directory_peers.clone(),
            mdns_secret: None,
            revoked_peer_ids: self.revoked_peer_ids.iter().copied().collect(),
            revoked_pubkey_sha384: self
                .revoked_pubkey_sha384
                .iter()
                .map(|h| h.to_vec())
                .collect(),
            user_id: self.user_id,
            user_epoch: self.user_epoch,
            dir_seq: self.dir_seq,
            lan_discovery_key: self.lan_discovery_key,
            peer_directory_sha384: self.peer_directory_sha384.clone(),
            passport: self.passport.as_ref().map(|p| (**p).clone()),
            passport_expires_at_unix: self.passport_expires_at_unix,
            passport_refreshed_at_unix: self.passport_refreshed_at_unix,
            relay_map_envelope: self.relay_map_envelope.clone(),
            relay_map_seq: self.relay_map_seq,
            relay_map_sha384: self.relay_map_sha384.clone(),
            cached_lan_addrs: self.cached_lan_addrs.clone(),
        };
        let outcome = match apply_verified_peer_directory(&mut temp, &resp.peer_directory, false) {
            Ok(o) => o,
            Err(_) => return false,
        };
        if matches!(outcome, ApplyPeerDirOutcome::SelfRevoked { .. }) {
            let failed = Zeroizing::new(*raw_token);
            self.handle_hub_unauthorized(&failed);
            return false;
        }
        let _ = apply_verified_relay_map(&mut temp, &resp.relay_map, resp.relay_map_envelope.clone());
        let now = now_unix_secs();
        self.user_id = temp.user_id;
        self.user_epoch = temp.user_epoch;
        self.dir_seq = temp.dir_seq;
        self.peer_directory_sha384 = temp.peer_directory_sha384.clone();
        self.lan_discovery_key = temp.lan_discovery_key;
        self.peer_directory_peers = temp
            .trusted_peers
            .iter()
            .filter(|p| p.hub_only)
            .cloned()
            .collect();
        self.cached_lan_addrs = temp.cached_lan_addrs.clone();
        self.passport = Some(Zeroizing::new(resp.passport.clone()));
        self.passport_expires_at_unix = resp.passport_expires_at_unix;
        self.passport_refreshed_at_unix = now;
        if temp.relay_map_seq >= self.relay_map_seq || self.relay_map.is_none() {
            self.relay_map = Some(resp.relay_map);
            self.relay_map_envelope = temp.relay_map_envelope.clone();
            self.relay_map_seq = temp.relay_map_seq;
            self.relay_map_sha384 = temp.relay_map_sha384.clone();
        }
        self.rebuild_trust_state_from_peers();
        let tok_sha = encode_hex(&sha384_bytes(raw_token));
        self.emit_credentials_update(&HubCredentialsUpdate {
            expected_token_sha384_hex: Some(tok_sha),
            user_id: self.user_id,
            user_epoch: Some(self.user_epoch),
            dir_seq: Some(self.dir_seq),
            peer_directory_sha384: self.peer_directory_sha384.clone(),
            lan_discovery_key: self.lan_discovery_key,
            passport: Some(resp.passport),
            passport_expires_at_unix: Some(self.passport_expires_at_unix),
            passport_refreshed_at_unix: Some(now),
            relay_map_envelope: self.relay_map_envelope.clone(),
            relay_map_seq: Some(self.relay_map_seq),
            relay_map_sha384: self.relay_map_sha384.clone(),
            hub_trusted_peers: Some(self.peer_directory_peers.clone()),
            authenticated_lan_addr: None,
            authenticated_lan_addrs: Vec::new(),
        });
        true
    }

    /// Calls `POST /api/v1/ime/passport/refresh` on `imehub.socie.link` (the ONLY place where
    /// `device_token` leaves the device post-pairing) to refresh the 14-day `Passport`,
    /// `PeerDirectory`, and `RelayMap` with strict ClientKey signature & anti-rollback checks.
    fn refresh_passport_from_imehub(
        &mut self,
        cancel_rx: &mut tokio::sync::watch::Receiver<u64>,
        start_cancel_gen: u64,
        timeout: Duration,
    ) -> Result<bool, FfiError> {
        let Some(raw_token) = self.device_token else {
            return Ok(false);
        };
        if self.hub_client.is_none() {
            self.hub_client =
                HubClient::new_with_timeout(&self.hub_base_url, HUB_CLIENT_SHORT_TIMEOUT).ok();
        }
        let Some(hub) = self.hub_client.clone() else {
            return Ok(false);
        };
        let token = Zeroizing::new(raw_token);
        let expected_uid = self.user_id;
        let client_keys = Arc::clone(&self.client_keys);
        let allow_dev = is_dev_loopback_hub_url(&self.hub_base_url);
        let rt = self.rt()?;
        let fetched = rt.block_on(async {
            tokio::select! {
                _ = wait_cancel_gen(cancel_rx, start_cancel_gen) => None,
                res = tokio::time::timeout(
                    timeout,
                    tokio::task::spawn_blocking(move || {
                        hub.refresh_passport(&token, expected_uid, None, &client_keys, allow_dev)
                    }),
                ) => Some(res),
            }
        });
        let Some(fetched) = fetched else {
            return Err(FfiError::Engine("P2P wakeup cancelled".to_owned()));
        };
        match fetched {
            Ok(Ok(Ok(resp))) => Ok(self.apply_passport_refresh_response(&raw_token, resp)),
            Ok(Ok(Err(err))) if err.is_unauthorized() => {
                let failed = Zeroizing::new(raw_token);
                self.handle_hub_unauthorized(&failed);
                Ok(false)
            }
            _ => Ok(false),
        }
    }

    fn try_fetch_fallback_relay_map(
        &mut self,
        cancel_rx: &mut tokio::sync::watch::Receiver<u64>,
        start_cancel_gen: u64,
        timeout: Duration,
    ) -> Result<bool, FfiError> {
        let url = self.fallback_relay_map_url.clone();
        let keys = Arc::clone(&self.client_keys);
        let allow_dev = is_dev_loopback_hub_url(&self.hub_base_url) || is_dev_loopback_hub_url(&url);
        let rt = self.rt()?;
        let fetched = rt.block_on(async {
            tokio::select! {
                _ = wait_cancel_gen(cancel_rx, start_cancel_gen) => None,
                res = tokio::time::timeout(
                    timeout,
                    tokio::task::spawn_blocking(move || {
                        fetch_signed_relay_map_url(&url, &keys, allow_dev, timeout)
                    }),
                ) => Some(res),
            }
        });
        let Some(fetched) = fetched else {
            return Err(FfiError::Engine("P2P wakeup cancelled".to_owned()));
        };
        let Ok(Ok(Ok((verified_rm, env)))) = fetched else {
            return Ok(false);
        };
        if verified_rm
            .check_anti_rollback(self.relay_map_seq, self.relay_map_sha384.as_deref())
            .is_err()
        {
            return Ok(false);
        }
        if verified_rm.map_seq > self.relay_map_seq || self.relay_map.is_none() {
            self.relay_map_seq = verified_rm.map_seq;
            self.relay_map_sha384 = Some(verified_rm.content_sha384.to_vec());
            self.relay_map_envelope = Some(env.clone());
            self.relay_map = Some(verified_rm);
            let mut upd = HubCredentialsUpdate::default();
            upd.relay_map_envelope = Some(env);
            upd.relay_map_seq = Some(self.relay_map_seq);
            upd.relay_map_sha384 = self.relay_map_sha384.clone();
            self.emit_credentials_update(&upd);
            return Ok(true);
        }
        Ok(false)
    }

    /// Concurrently queries up to 4 healthy nodes in `relay_map` for `/api/v1/ime/peers`
    /// using ONLY `Passport` (never `device_token`). Returns `(any_ok, any_auth_rejected, nodes_online)`.
    fn query_multinode_cloud_peers(
        &self,
        relay_map: &VerifiedRelayMap,
        passport: &str,
        cancel_rx: &mut tokio::sync::watch::Receiver<u64>,
        start_cancel_gen: u64,
        timeout: Duration,
    ) -> Result<MultinodePeersResult, FfiError> {
        let nodes: Vec<(String, String, i32)> = relay_map
            .sorted_nodes()
            .into_iter()
            .take(MAX_CONCURRENT_RELAY_NODES)
            .map(|n| (n.id.clone(), n.signal_base_url.clone(), n.priority))
            .collect();
        if nodes.is_empty() {
            return Ok((false, false, Vec::new()));
        }
        let rt = self.rt()?;
        let pass_arc = Arc::new(Zeroizing::new(passport.to_owned()));
        let res = rt.block_on(async {
            let mut set = tokio::task::JoinSet::new();
            for (node_id, sig_url, prio) in nodes {
                let p = Arc::clone(&pass_arc);
                set.spawn(async move {
                    let sig_url_req = sig_url.clone();
                    let call = tokio::task::spawn_blocking(move || {
                        let cli = RelayNodeClient::new_with_timeout(&sig_url_req, timeout)?;
                        cli.get_peers(&p)
                    });
                    match tokio::time::timeout(timeout, call).await {
                        Ok(Ok(Ok(snap))) => (true, false, Some((node_id, sig_url, prio, snap.peers))),
                        Ok(Ok(Err(err))) => (false, err.is_unauthorized(), None),
                        _ => (false, false, None),
                    }
                });
            }
            let mut any_ok = false;
            let mut any_auth_rej = false;
            let mut results = Vec::new();
            loop {
                tokio::select! {
                    biased;
                    _ = wait_cancel_gen(cancel_rx, start_cancel_gen) => {
                        set.abort_all();
                        return None;
                    }
                    next = set.join_next() => {
                        match next {
                            Some(Ok((ok, rej, item))) => {
                                any_ok |= ok;
                                any_auth_rej |= rej;
                                if let Some(entry) = item {
                                    results.push(entry);
                                }
                            }
                            Some(Err(_)) => {}
                            None => break,
                        }
                    }
                }
            }
            Some((any_ok, any_auth_rej, results))
        });
        res.ok_or_else(|| FfiError::Engine("P2P wakeup cancelled".to_owned()))
    }

    fn collect_l0_compute_ids(&self) -> Vec<[u8; 16]> {
        let mut ids: Vec<[u8; 16]> = Vec::new();
        for p in &self.peer_directory_peers {
            if p.can_serve_compute
                && p.device_id != self.local_device_id
                && p.device_id != [0_u8; 16]
                && !ids.contains(&p.device_id)
            {
                ids.push(p.device_id);
            }
        }
        // Include locally QR+Hub dual-paired compute PCs (`!hub_only`) as well.
        for (_, id, _) in &self.local_trusted_meta {
            if *id != self.local_device_id && *id != [0_u8; 16] && !ids.contains(id) {
                ids.push(*id);
            }
        }
        ids
    }

    fn install_probed_winner(&mut self, probed: ProbedCandidate) -> Result<P2pConnection, FfiError> {
        self.close_active_conn(b"reelected");
        // Record LAN `ip:port` ONLY after completing mutual ML-DSA-87 handshake (§4.1)!
        if probed.info.is_lan && probed.probe.device_id != [0_u8; 16] {
            let remote = probed.conn.remote_address();
            let mut tmp_blob = DeviceCredentialsBlob {
                version: 1,
                device_id: self.local_device_id,
                mldsa87_seed: [0_u8; MLDSA87_SEED_BYTES],
                device_token: None,
                hub_base_url: String::new(),
                trusted_peers: Vec::new(),
                mdns_secret: None,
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
                cached_lan_addrs: self.cached_lan_addrs.clone(),
            };
            let allow_test_local_cache = {
                #[cfg(test)]
                {
                    self.enable_l0_lan_probe_in_test
                }
                #[cfg(not(test))]
                {
                    false
                }
            };
            if tmp_blob.record_authenticated_lan_addr(
                probed.probe.device_id,
                remote,
                allow_test_local_cache,
            ) {
                self.cached_lan_addrs = std::mem::take(&mut tmp_blob.cached_lan_addrs);
                let mut upd = HubCredentialsUpdate::default();
                upd.authenticated_lan_addr = Some((probed.probe.device_id, remote.to_string()));
                self.emit_credentials_update(&upd);
            }
        }
        if let Some(sig_url) = probed.signal_base_url {
            self.active_relay_node_url = Some(sig_url);
        }
        let conn_waiters: DatagramWaiterMap = Arc::new(Mutex::new(HashMap::new()));
        let rt = self.rt_arc()?;
        self.listener_task = Some(spawn_incoming_bi_listener(
            &rt,
            probed.conn.clone(),
            Arc::clone(&self.pending_lua),
            Arc::clone(&self.clipboard_sync_enabled),
            Arc::clone(&self.incoming_clipboard),
        ));
        self.datagram_rx_task = Some(spawn_datagram_rx_router(
            &rt,
            probed.conn.clone(),
            Arc::clone(&conn_waiters),
        ));
        self.datagram_waiters = conn_waiters;
        self.cooldown_until = None;
        self.consecutive_dial_failures = 0;
        self.consecutive_timeouts = 0;
        self.last_direct_fail_reason = if probed.info.channel == "RELAY" {
            let t = &probed.telemetry;
            if t.skipped_symmetric_nat.load(Ordering::Acquire) {
                "symmetric_nat"
            } else if t.stun_probe_failed.load(Ordering::Acquire) {
                "stun_blocked"
            } else if t.attempted_punch.load(Ordering::Acquire) {
                "symmetric_nat"
            } else if t.attempted_lan.load(Ordering::Acquire) {
                "lan_timeout"
            } else {
                "ipv6_unavailable"
            }
            .to_owned()
        } else {
            String::new()
        };
        self.active_relay = probed.relay;
        self.active_peer = Some(probed.info);
        self.peer_max_rank_candidate_chars = Some(probed.peer_max_rank_candidate_chars);
        self.conn = Some(probed.conn.clone());
        Ok(probed.conn)
    }

    fn elect_and_connect(&mut self, bypass_cooldown: bool) -> Result<P2pConnection, FfiError> {
        self.elect_and_connect_with_stun(bypass_cooldown, None)
    }

    fn elect_and_connect_with_stun(
        &mut self,
        bypass_cooldown: bool,
        stun_probe_override: Option<Vec<SocketAddr>>,
    ) -> Result<P2pConnection, FfiError> {
        self.elect_and_connect_inner(bypass_cooldown, stun_probe_override, true)
    }

    fn elect_and_connect_inner(
        &mut self,
        bypass_cooldown: bool,
        stun_probe_override: Option<Vec<SocketAddr>>,
        allow_auth_retry: bool,
    ) -> Result<P2pConnection, FfiError> {
        if !bypass_cooldown && self.cooldown_until.is_some_and(|until| Instant::now() < until) {
            return Err(FfiError::Engine("P2P reconnect cooldown active".to_owned()));
        }
        let has_cached_lan = !self.cached_lan_addrs.is_empty();
        let has_hub_or_passport = self.device_token.is_some() || self.passport.is_some();
        if self.peer_addr.is_none()
            && self.extra_lan_addrs.is_empty()
            && !has_cached_lan
            && !has_hub_or_passport
        {
            return Err(FfiError::Engine(
                "no LAN peer address or Hub account configured".to_owned(),
            ));
        }

        let mut cancel_rx = self.cancel_tx.subscribe();
        let start_cancel_gen = *cancel_rx.borrow();

        let primary_lan = self.peer_addr;
        let extra_lan = self.extra_lan_addrs.clone();
        let race_budget_ms = if has_hub_or_passport {
            P2P_WAN_RACE_BUDGET_MS
        } else {
            P2P_LAN_RACE_BUDGET_MS
        };
        let overall_deadline = Instant::now() + Duration::from_millis(race_budget_ms);

        let now = now_unix_secs();
        let passport_missing = self
            .passport
            .as_deref()
            .is_none_or(|p| p.trim().is_empty());
        let passport_expiring = self.passport_expires_at_unix > 0
            && self.passport_expires_at_unix.saturating_sub(now) < PASSPORT_MIN_REMAINING_SECS;
        let passport_stale_24h = self.passport_refreshed_at_unix == 0
            || now.saturating_sub(self.passport_refreshed_at_unix) >= PASSPORT_REFRESH_INTERVAL_SECS;
        let need_passport_refresh =
            self.device_token.is_some() && (passport_missing || passport_expiring || passport_stale_24h);

        let should_run_l0 = {
            #[cfg(test)]
            {
                self.enable_l0_lan_probe_in_test && self.lan_discovery_key.is_some()
            }
            #[cfg(not(test))]
            {
                self.lan_discovery_key.is_some()
            }
        };
        let l0_compute_ids = if should_run_l0 {
            self.collect_l0_compute_ids()
        } else {
            Vec::new()
        };
        let l0_probe_dests: Vec<SocketAddr> = {
            #[cfg(test)]
            {
                if let Some(d) = self.test_l0_probe_dest {
                    vec![d]
                } else {
                    default_lan_probe_destinations()
                }
            }
            #[cfg(not(test))]
            {
                default_lan_probe_destinations()
            }
        };
        let cached_peers = self
            .cached_cloud_peers
            .as_ref()
            .filter(|(ts, _)| ts.elapsed() < Duration::from_secs(HUB_PEERS_CACHE_SECS))
            .map(|(_, peers)| peers.clone());

        // Step 1 (L0 Zero-Server Fast Path, `ime-relay-design.md` §4.1):
        // When `has_hub_or_passport` is true, `cached_cloud_peers` is cold, and we have L0/local
        // LAN candidates, race L0 UDP discovery + direct LAN dial CONCURRENTLY against any due
        // `imehub` refresh or cloud `/peers` fetch!
        // - On the same LAN (even with total internet blackout!), L0 connects in ~10ms without
        //   blocking on hanging cloud/imehub/fallback HTTP requests.
        // - Cross-network (5G / remote Wi-Fi), cloud discovery runs at `t = 0ms` with zero
        //   serial 120ms L0 penalty!
        let mut l0_discovered_lan: HashMap<[u8; 16], Vec<SocketAddr>> = HashMap::new();
        let mut l0_probed_with_key: Option<[u8; LAN_DISCOVERY_KEY_BYTES]> = None;
        let has_any_l0_source = primary_lan.is_some()
            || !extra_lan.is_empty()
            || !self.cached_lan_addrs.is_empty()
            || (should_run_l0 && !l0_compute_ids.is_empty());

        let mut pre_fetched_cloud: Option<MultinodePeersResult> = None;
        let mut passport_refresh_done = false;

        if has_hub_or_passport && cached_peers.is_none() && has_any_l0_source {
            let lan_key_opt = should_run_l0.then_some(self.lan_discovery_key).flatten();
            let cached_lan_snapshot = self.cached_lan_addrs.clone();
            let c4_l0 = Arc::clone(&self.client_v4);
            let c6_l0 = self.client_v6.clone();
            let tm_l0 = Arc::clone(&self.trusted_meta);
            let l0_found_shared: Arc<Mutex<HashMap<[u8; 16], Vec<SocketAddr>>>> =
                Arc::new(Mutex::new(HashMap::new()));
            let l0_found_bg = Arc::clone(&l0_found_shared);
            let l0_probe_completed = Arc::new(AtomicBool::new(false));
            let l0_probe_completed_bg = Arc::clone(&l0_probe_completed);

            // Prepare optional concurrent cloud task (either Passport refresh if due, or direct `/peers`).
            let raw_tok_for_refresh = need_passport_refresh.then_some(self.device_token).flatten();
            if raw_tok_for_refresh.is_some() && self.hub_client.is_none() {
                self.hub_client =
                    HubClient::new_with_timeout(&self.hub_base_url, HUB_CLIENT_SHORT_TIMEOUT).ok();
            }
            let hub_for_refresh = raw_tok_for_refresh
                .and_then(|_| self.hub_client.clone());
            let expected_uid_refresh = self.user_id;
            let client_keys_refresh = Arc::clone(&self.client_keys);
            let allow_dev_refresh = is_dev_loopback_hub_url(&self.hub_base_url);

            let peers_req_params = if raw_tok_for_refresh.is_none() {
                self.passport.clone().and_then(|p| {
                    let rm = self.ensure_relay_map()?;
                    let nodes: Vec<(String, String, i32)> = rm
                        .sorted_nodes()
                        .into_iter()
                        .take(MAX_CONCURRENT_RELAY_NODES)
                        .map(|n| (n.id.clone(), n.signal_base_url.clone(), n.priority))
                        .collect();
                    (!nodes.is_empty()).then_some((p, nodes))
                })
            } else {
                None
            };

            enum ConcurrentOutcome {
                Cancelled,
                L0Winner {
                    winner: Box<ProbedCandidate>,
                    refresh_res: Box<Option<PassportRefreshOutcome>>,
                },
                CloudFirst {
                    refresh_res: Box<Option<PassportRefreshOutcome>>,
                    peers_res: Option<MultinodePeersResult>,
                },
            }

            let cloud_timeout = overall_deadline
                .saturating_duration_since(Instant::now())
                .min(Duration::from_millis(HUB_GET_PEERS_TIMEOUT_MS));
            let rt = self.rt()?;
            let concurrent_res = rt.block_on({
                let mut cancel_rx_c = cancel_rx.clone();
                let mut cancel_rx_top = cancel_rx.clone();
                let extra_lan_l0 = extra_lan.clone();
                let l0_ids = l0_compute_ids.clone();
                let l0_dests = l0_probe_dests.clone();
                async move {
                    let l0_fut = async move {
                        let mut initial_targets = build_dial_targets(
                            primary_lan,
                            &extra_lan_l0,
                            &cached_lan_snapshot,
                            &HashMap::new(),
                            None,
                            false,
                        );
                        let mut dialed_lan: HashSet<SocketAddr> = HashSet::new();
                        for t in &initial_targets {
                            for &a in &t.lan_addrs {
                                dialed_lan.insert(a);
                            }
                        }
                        let mut dial_set: tokio::task::JoinSet<Option<ProbedCandidate>> =
                            tokio::task::JoinSet::new();
                        let spawn_lan_dial =
                            |set: &mut tokio::task::JoinSet<Option<ProbedCandidate>>,
                             target: DialTarget,
                             c4: &Arc<P2pClient>,
                             c6: &Option<Arc<P2pClient>>,
                             tm: &TrustedPeerMetaList,
                             crx: &tokio::sync::watch::Receiver<u64>| {
                                let c4_i = Arc::clone(c4);
                                let c6_i = c6.clone();
                                let tm_i = Arc::clone(tm);
                                let cancel_i = crx.clone();
                                set.spawn(async move {
                                    dial_single_target(
                                        target,
                                        c4_i,
                                        c6_i,
                                        None,
                                        tm_i,
                                        Arc::new(AtomicBool::new(false)),
                                        Arc::new(DialAttemptTelemetry::default()),
                                        Arc::new(tokio::sync::OnceCell::new()),
                                        None,
                                        None,
                                        cancel_i,
                                        start_cancel_gen,
                                    )
                                    .await
                                });
                            };
                        for t in initial_targets.drain(..) {
                            spawn_lan_dial(&mut dial_set, t, &c4_l0, &c6_l0, &tm_l0, &cancel_rx_c);
                        }

                        let mut probe_handle = lan_key_opt.filter(|_| !l0_ids.is_empty()).map(|key| {
                            tokio::spawn(async move {
                                probe_lan_peers(
                                    &key,
                                    &l0_ids,
                                    &l0_dests,
                                    Duration::from_millis(L0_LAN_PROBE_TIMEOUT_MS),
                                    cfg!(test),
                                )
                                .await
                            })
                        });

                        let mut collected: Vec<ProbedCandidate> = Vec::new();
                        let mut grace_deadline: Option<Instant> = None;
                        let l0_cap = Instant::now() + Duration::from_millis(P2P_LAN_HEADSTART_MS + 150);

                        loop {
                            let has_probe = probe_handle.is_some();
                            if !has_probe && dial_set.is_empty() {
                                break;
                            }
                            let now = Instant::now();
                            let cap = match grace_deadline {
                                Some(g) => g.min(l0_cap),
                                None => l0_cap,
                            };
                            if now >= cap {
                                break;
                            }
                            let wait = cap.saturating_duration_since(now);
                            tokio::select! {
                                biased;
                                _ = wait_cancel_gen(&mut cancel_rx_c, start_cancel_gen) => {
                                    if let Some(h) = probe_handle.take() {
                                        h.abort();
                                    }
                                    dial_set.abort_all();
                                    close_probed_candidates(collected, b"wakeup-cancelled");
                                    return None;
                                }
                                probe_res = async {
                                    match probe_handle.as_mut() {
                                        Some(h) => h.await,
                                        None => std::future::pending().await,
                                    }
                                }, if has_probe => {
                                    probe_handle = None;
                                    if let Ok(Ok(found)) = probe_res {
                                        l0_probe_completed_bg.store(true, Ordering::Release);
                                        if let Ok(mut g) = l0_found_bg.lock() {
                                            *g = found.clone();
                                        }
                                        for (dev_id, addrs) in found {
                                            let fresh: Vec<SocketAddr> = addrs
                                                .into_iter()
                                                .filter(|a| {
                                                    a.port() != 0
                                                        && !is_virtual_relay_addr(*a)
                                                        && dialed_lan.insert(*a)
                                                })
                                                .collect();
                                            if !fresh.is_empty() {
                                                let t = DialTarget {
                                                    device_id: Some(dev_id),
                                                    relay_target: None,
                                                    signal_base_url: None,
                                                    peer_nat_type: NatType::Unknown,
                                                    fallback_name: "PC".to_owned(),
                                                    lan_addrs: fresh,
                                                    ipv6_addrs: Vec::new(),
                                                    stun_v4: None,
                                                    fallback_infer_ms: 4,
                                                    fallback_on_ac: true,
                                                };
                                                spawn_lan_dial(&mut dial_set, t, &c4_l0, &c6_l0, &tm_l0, &cancel_rx_c);
                                            }
                                        }
                                    }
                                }
                                joined = dial_set.join_next(), if !dial_set.is_empty() => {
                                    if let Some(Ok(Some(cand))) = joined {
                                        let is_fast = cand.info.is_lan
                                            && cand.probe.on_ac_power
                                            && cand.probe.has_neural
                                            && cand.probe.effective_ms() <= FAST_LAN_SHORTCIRCUIT_MS;
                                        collected.push(cand);
                                        if is_fast || (!has_probe && dial_set.is_empty()) {
                                            break;
                                        }
                                        if grace_deadline.is_none() {
                                            grace_deadline = Some(
                                                Instant::now()
                                                    + Duration::from_millis(MULTI_PEER_GRACE_WINDOW_MS),
                                            );
                                        }
                                    }
                                }
                                _ = tokio::time::sleep(wait) => break,
                            }
                        }
                        if let Some(h) = probe_handle.take() {
                            h.abort();
                        }
                        dial_set.abort_all();
                        select_probed_winner(collected)
                    };

                    let mut refresh_handle = match (raw_tok_for_refresh, hub_for_refresh) {
                        (Some(tok), Some(hub)) if !cloud_timeout.is_zero() => {
                            let tok_z = Zeroizing::new(tok);
                            Some(tokio::spawn(async move {
                                tokio::time::timeout(
                                    cloud_timeout,
                                    tokio::task::spawn_blocking(move || {
                                        hub.refresh_passport(
                                            &tok_z,
                                            expected_uid_refresh,
                                            None,
                                            &client_keys_refresh,
                                            allow_dev_refresh,
                                        )
                                    }),
                                )
                                .await
                                .ok()
                                .and_then(Result::ok)
                            }))
                        }
                        _ => None,
                    };

                    let mut peers_handle = if let Some((pass, nodes)) = peers_req_params {
                        if !cloud_timeout.is_zero() {
                            let pass_arc = Arc::new(pass);
                            Some(tokio::spawn(async move {
                                let mut set = tokio::task::JoinSet::new();
                                for (node_id, sig_url, prio) in nodes {
                                    let p = Arc::clone(&pass_arc);
                                    set.spawn(async move {
                                        let sig_url_req = sig_url.clone();
                                        let call = tokio::task::spawn_blocking(move || {
                                            let cli = RelayNodeClient::new_with_timeout(
                                                &sig_url_req,
                                                cloud_timeout,
                                            )?;
                                            cli.get_peers(&p)
                                        });
                                        match tokio::time::timeout(cloud_timeout, call).await {
                                            Ok(Ok(Ok(snap))) => (
                                                true,
                                                false,
                                                Some((node_id, sig_url, prio, snap.peers)),
                                            ),
                                            Ok(Ok(Err(err))) => (false, err.is_unauthorized(), None),
                                            _ => (false, false, None),
                                        }
                                    });
                                }
                                let mut any_ok = false;
                                let mut any_auth_rej = false;
                                let mut results = Vec::new();
                                while let Some(next) = set.join_next().await {
                                    if let Ok((ok, rej, item)) = next {
                                        any_ok |= ok;
                                        any_auth_rej |= rej;
                                        if let Some(entry) = item {
                                            results.push(entry);
                                        }
                                    }
                                }
                                (any_ok, any_auth_rej, results)
                            }))
                        } else {
                            None
                        }
                    } else {
                        None
                    };

                    tokio::pin!(l0_fut);
                    let mut l0_done = false;
                    let mut refresh_res_saved = None;
                    let mut peers_res_saved = None;

                    loop {
                        let has_cloud = refresh_handle.is_some() || peers_handle.is_some();
                        if l0_done && !has_cloud {
                            return ConcurrentOutcome::CloudFirst {
                                refresh_res: Box::new(refresh_res_saved),
                                peers_res: peers_res_saved,
                            };
                        }
                        tokio::select! {
                            biased;
                            _ = wait_cancel_gen(&mut cancel_rx_top, start_cancel_gen) => {
                                if let Some(h) = refresh_handle.take() {
                                    h.abort();
                                }
                                if let Some(h) = peers_handle.take() {
                                    h.abort();
                                }
                                return ConcurrentOutcome::Cancelled;
                            }
                            l0_res = &mut l0_fut, if !l0_done => {
                                l0_done = true;
                                if let Some(winner) = l0_res {
                                    // L0 LAN connected! If a 24h Passport refresh is already in flight,
                                    // give a healthy `imehub` up to 120ms to finish so the fresh Passport
                                    // persists alongside `authenticated_lan_addr`, while never blocking
                                    // on a black-holed internet!
                                    if let Some(h) = refresh_handle.take() {
                                        let mut h = h;
                                        if let Ok(Ok(res)) =
                                            tokio::time::timeout(Duration::from_millis(120), &mut h)
                                                .await
                                        {
                                            refresh_res_saved = res;
                                        } else {
                                            h.abort();
                                        }
                                    }
                                    if let Some(h) = peers_handle.take() {
                                        h.abort();
                                    }
                                    return ConcurrentOutcome::L0Winner {
                                        winner: Box::new(winner),
                                        refresh_res: Box::new(refresh_res_saved),
                                    };
                                }
                            }
                            r = async {
                                match refresh_handle.as_mut() {
                                    Some(h) => h.await,
                                    None => std::future::pending().await,
                                }
                            }, if refresh_handle.is_some() => {
                                refresh_handle = None;
                                if let Ok(inner) = r {
                                    refresh_res_saved = inner;
                                }
                                // Only short-circuit ahead of L0 if `imehub` actually responded
                                // (succeeded or returned 401 unauthorized). On fast offline/DNS
                                // errors, keep waiting for `l0_fut` so zero-server LAN still wins!
                                let hub_responded = match &refresh_res_saved {
                                    Some(Ok(_)) => true,
                                    Some(Err(err)) => err.is_unauthorized(),
                                    None => false,
                                };
                                if hub_responded {
                                    if let Some(h) = peers_handle.take() {
                                        h.abort();
                                    }
                                    return ConcurrentOutcome::CloudFirst {
                                        refresh_res: Box::new(refresh_res_saved),
                                        peers_res: peers_res_saved,
                                    };
                                }
                            }
                            p = async {
                                match peers_handle.as_mut() {
                                    Some(h) => h.await,
                                    None => std::future::pending().await,
                                }
                            }, if peers_handle.is_some() => {
                                peers_handle = None;
                                if let Ok(res) = p {
                                    peers_res_saved = Some(res);
                                }
                                // Short-circuit ahead of L0 only when cloud returned online peers
                                // or an auth rejection; if cloud is offline or shows 0 peers,
                                // let L0 LAN discovery finish!
                                if peers_res_saved.as_ref().is_some_and(|(_, rej, results)| {
                                    *rej || results.iter().any(|(_, _, _, ps)| !ps.is_empty())
                                }) {
                                    if let Some(h) = refresh_handle.take() {
                                        h.abort();
                                    }
                                    return ConcurrentOutcome::CloudFirst {
                                        refresh_res: Box::new(refresh_res_saved),
                                        peers_res: peers_res_saved,
                                    };
                                }
                            }
                        }
                    }
                }
            });

            if let Ok(g) = l0_found_shared.lock() {
                l0_discovered_lan = g.clone();
            }
            if l0_probe_completed.load(Ordering::Acquire) {
                l0_probed_with_key = lan_key_opt;
            }

            match concurrent_res {
                ConcurrentOutcome::Cancelled => {
                    return Err(FfiError::Engine("P2P wakeup cancelled".to_owned()));
                }
                ConcurrentOutcome::L0Winner {
                    winner,
                    refresh_res,
                } => {
                    let mut winner = *winner;
                    if let (Some(raw_tok), Some(res)) = (raw_tok_for_refresh, *refresh_res) {
                        match res {
                            Ok(resp) => {
                                let _ = self.apply_passport_refresh_response(&raw_tok, resp);
                            }
                            Err(err) if err.is_unauthorized() => {
                                let failed = Zeroizing::new(raw_tok);
                                self.handle_hub_unauthorized(&failed);
                            }
                            Err(_) => {}
                        }
                    }
                    let still_pinned = self.trust_state.lock().ok().is_some_and(|guard| {
                        extract_peer_mldsa87_pubkey(&winner.conn)
                            .is_ok_and(|pk| guard.pinned_pubkeys.iter().any(|k| k == &pk))
                    });
                    if still_pinned {
                        self.last_election_at = Some(Instant::now());
                        return self.install_probed_winner(winner);
                    }
                    winner.conn.close(0u32.into(), b"hub-revoked");
                    if let Some(mut relay) = winner.relay.take() {
                        relay.shutdown();
                    }
                    passport_refresh_done = true;
                }
                ConcurrentOutcome::CloudFirst {
                    refresh_res,
                    peers_res,
                } => {
                    if let Some(raw_tok) = raw_tok_for_refresh {
                        passport_refresh_done = true;
                        if let Some(res) = *refresh_res {
                            match res {
                                Ok(resp) => {
                                    let _ = self.apply_passport_refresh_response(&raw_tok, resp);
                                }
                                Err(err) if err.is_unauthorized() => {
                                    let failed = Zeroizing::new(raw_tok);
                                    self.handle_hub_unauthorized(&failed);
                                }
                                Err(_) => {}
                            }
                        }
                    }
                    pre_fetched_cloud = peers_res;
                }
            }
        } else {
            // Standard sequential path (no concurrent L0 source, or `cached_cloud_peers` already warm).
            if need_passport_refresh {
                let rem = overall_deadline
                    .saturating_duration_since(Instant::now())
                    .min(Duration::from_millis(HUB_GET_PEERS_TIMEOUT_MS));
                if !rem.is_zero() {
                    let _ = self.refresh_passport_from_imehub(&mut cancel_rx, start_cancel_gen, rem)?;
                }
                passport_refresh_done = true;
            }
            if *cancel_rx.borrow() != start_cancel_gen {
                return Err(FfiError::Engine("P2P wakeup cancelled".to_owned()));
            }
            if should_run_l0 && !l0_compute_ids.is_empty() {
                if let Some(lan_key) = self.lan_discovery_key {
                    let rt = self.rt()?;
                    let probed = rt.block_on(async {
                        tokio::select! {
                            _ = wait_cancel_gen(&mut cancel_rx, start_cancel_gen) => None,
                            res = probe_lan_peers(
                                &lan_key,
                                &l0_compute_ids,
                                &l0_probe_dests,
                                Duration::from_millis(L0_LAN_PROBE_TIMEOUT_MS),
                                cfg!(test),
                            ) => Some(res),
                        }
                    });
                    let Some(probed) = probed else {
                        return Err(FfiError::Engine("P2P wakeup cancelled".to_owned()));
                    };
                    if let Ok(found) = probed {
                        l0_discovered_lan = found;
                        l0_probed_with_key = Some(lan_key);
                    }
                }
            }
        }
        let _ = passport_refresh_done;

        let cloud_peers: Option<Vec<MergedCloudPeer>> = if let Some(cached) = cached_peers {
            Some(cached)
        } else if let Some(passport_cur) = self.passport.clone() {
            if let Some(relay_map) = self.ensure_relay_map() {
                let (mut any_ok, any_auth_rej, mut online_nodes) =
                    if let Some(prefetched) = pre_fetched_cloud {
                        prefetched
                    } else {
                        let remaining = overall_deadline
                            .saturating_duration_since(Instant::now())
                            .min(Duration::from_millis(HUB_GET_PEERS_TIMEOUT_MS));
                        if !remaining.is_zero() {
                            self.query_multinode_cloud_peers(
                                &relay_map,
                                &passport_cur,
                                &mut cancel_rx,
                                start_cancel_gen,
                                remaining,
                            )?
                        } else {
                            (false, false, Vec::new())
                        }
                    };
                if any_auth_rej && self.device_token.is_some() {
                    let rem2 = overall_deadline
                        .saturating_duration_since(Instant::now())
                        .min(Duration::from_millis(HUB_GET_PEERS_TIMEOUT_MS));
                    if !rem2.is_zero()
                        && self.refresh_passport_from_imehub(&mut cancel_rx, start_cancel_gen, rem2)?
                    {
                        if let (Some(fresh_pass), Some(fresh_rm)) =
                            (self.passport.clone(), self.ensure_relay_map())
                        {
                            let rem3 = overall_deadline
                                .saturating_duration_since(Instant::now())
                                .min(Duration::from_millis(HUB_GET_PEERS_TIMEOUT_MS));
                            if !rem3.is_zero() {
                                let (ok2, _, nodes2) = self.query_multinode_cloud_peers(
                                    &fresh_rm,
                                    &fresh_pass,
                                    &mut cancel_rx,
                                    start_cancel_gen,
                                    rem3,
                                )?;
                                any_ok = ok2;
                                online_nodes = nodes2;
                            }
                        }
                    }
                } else if !any_ok && !any_auth_rej {
                    // All known cloud nodes unreachable -> try Cloudflare Pages signed `relay-map.json` fallback!
                    let rem_fb = overall_deadline
                        .saturating_duration_since(Instant::now())
                        .min(Duration::from_millis(HUB_GET_PEERS_TIMEOUT_MS));
                    if !rem_fb.is_zero()
                        && self.try_fetch_fallback_relay_map(&mut cancel_rx, start_cancel_gen, rem_fb)?
                    {
                        if let Some(fresh_rm) = self.ensure_relay_map() {
                            let rem_retry = overall_deadline
                                .saturating_duration_since(Instant::now())
                                .min(Duration::from_millis(HUB_GET_PEERS_TIMEOUT_MS));
                            if !rem_retry.is_zero() {
                                let (ok2, _, nodes2) = self.query_multinode_cloud_peers(
                                    &fresh_rm,
                                    &passport_cur,
                                    &mut cancel_rx,
                                    start_cancel_gen,
                                    rem_retry,
                                )?;
                                any_ok = ok2;
                                online_nodes = nodes2;
                            }
                        }
                    }
                }
                if any_ok {
                    if let Some((_, first_sig_url, _, _)) = online_nodes.first() {
                        self.active_relay_node_url = Some(first_sig_url.clone());
                    }
                    let merged = merge_cloud_online_with_verified_peers(
                        self.local_device_id,
                        &online_nodes,
                        &self.peer_directory_peers,
                        &self.local_trusted_meta,
                        &self.revoked_peer_ids,
                        &self.revoked_pubkey_sha384,
                    );
                    let has_online_compute = merged.iter().any(|e| e.online && e.can_serve_compute);
                    self.cached_cloud_peers = if has_online_compute {
                        Some((Instant::now(), merged.clone()))
                    } else {
                        None
                    };
                    Some(merged)
                } else {
                    None
                }
            } else {
                None
            }
        } else {
            None
        };

        if *cancel_rx.borrow() != start_cancel_gen {
            return Err(FfiError::Engine("P2P wakeup cancelled".to_owned()));
        }

        // Re-read after passport refresh & cloud `/peers` so a revocation never dials with stale credentials.
        let allow_dev = is_dev_loopback_hub_url(&self.hub_base_url);
        let cloud_ctx = self.passport.as_ref().and_then(|pass| {
            let rm = self.relay_map.clone()?;
            Some(Arc::new(DialCloudContext {
                self_device_id: self.local_device_id,
                passport: pass.clone(),
                relay_map: rm,
                lan_discovery_key: self.lan_discovery_key,
                allow_dev,
            }))
        });
        let cloud_auth_rejected_flag = Arc::new(AtomicBool::new(false));
        let had_online_compute = cloud_peers
            .as_deref()
            .is_some_and(|peers| peers.iter().any(|p| p.online && p.can_serve_compute));
        let l0_allowed_now = {
            #[cfg(test)]
            {
                self.enable_l0_lan_probe_in_test && self.lan_discovery_key.is_some()
            }
            #[cfg(not(test))]
            {
                self.lan_discovery_key.is_some()
            }
        };
        // Discard stale L0 LAN discoveries if `lan_discovery_key` rotated or Hub was revoked/unlinked,
        // and prune any peer that is no longer an active trusted compute peer after refresh.
        if l0_probed_with_key.is_some() && self.lan_discovery_key != l0_probed_with_key {
            l0_discovered_lan.clear();
        }
        if !l0_discovered_lan.is_empty() {
            let active_l0_ids: HashSet<[u8; 16]> =
                self.collect_l0_compute_ids().into_iter().collect();
            l0_discovered_lan.retain(|dev_id, _| active_l0_ids.contains(dev_id));
        }
        if let Some(cur_lan_key) = (!had_online_compute && l0_allowed_now)
            .then_some(self.lan_discovery_key)
            .flatten()
            .filter(|k| l0_probed_with_key != Some(*k))
        {
            l0_discovered_lan.clear();
            let fresh_ids = self.collect_l0_compute_ids();
            let rem_l0 = overall_deadline.saturating_duration_since(Instant::now());
            if !fresh_ids.is_empty() && !rem_l0.is_zero() {
                let probe_dur = Duration::from_millis(L0_LAN_PROBE_TIMEOUT_MS).min(rem_l0);
                let rt = self.rt()?;
                let probed = rt.block_on(async {
                    tokio::select! {
                        _ = wait_cancel_gen(&mut cancel_rx, start_cancel_gen) => None,
                        res = probe_lan_peers(
                            &cur_lan_key,
                            &fresh_ids,
                            &l0_probe_dests,
                            probe_dur,
                            cfg!(test),
                        ) => Some(res),
                    }
                });
                let Some(probed) = probed else {
                    return Err(FfiError::Engine("P2P wakeup cancelled".to_owned()));
                };
                if let Ok(found) = probed {
                    l0_discovered_lan = found;
                }
            }
        }
        let has_local_lan = primary_lan.is_some()
            || !extra_lan.is_empty()
            || !self.cached_lan_addrs.is_empty()
            || !l0_discovered_lan.is_empty();
        let cloud_relay_available = cloud_ctx.is_some();
        let targets = build_dial_targets(
            primary_lan,
            &extra_lan,
            &self.cached_lan_addrs,
            &l0_discovered_lan,
            cloud_peers.as_deref(),
            cloud_relay_available,
        );
        let target_telems: Vec<Arc<DialAttemptTelemetry>> = (0..targets.len())
            .map(|_| Arc::new(DialAttemptTelemetry::default()))
            .collect();
        let trusted_meta = Arc::clone(&self.trusted_meta);
        let client_v4 = Arc::clone(&self.client_v4);
        let client_v6 = self.client_v6.clone();
        let shared_stun: Arc<tokio::sync::OnceCell<DualStunResult>> =
            Arc::new(tokio::sync::OnceCell::new());
        let initial_self_nat = self
            .self_stun_cache
            .as_ref()
            .filter(|(ts, _)| ts.elapsed() < Duration::from_secs(STUN_NAT_CACHE_SECS))
            .map(|(_, r)| *r);
        let stun_override_for_retry = stun_probe_override.clone();
        let stun_override_arc = stun_probe_override.map(Arc::new);
        let rt = self.rt()?;

        let (winner, was_cancelled) = rt.block_on({
            let cloud_auth_rejected_flag = Arc::clone(&cloud_auth_rejected_flag);
            let target_telems = target_telems.clone();
            let shared_stun_race = Arc::clone(&shared_stun);
            let mut cancel_rx_race = cancel_rx.clone();
            async move {
                if *cancel_rx_race.borrow() != start_cancel_gen {
                    return (None, true);
                }
                if targets.is_empty() {
                    return (None, false);
                }
                let total_targets = targets.len();
                let (tx, mut rx) =
                    tokio::sync::mpsc::channel::<Option<ProbedCandidate>>(total_targets);
                let mut handles = Vec::with_capacity(total_targets);
                for (target, telem_i) in targets.into_iter().zip(target_telems) {
                    let tx_i = tx.clone();
                    let c4 = Arc::clone(&client_v4);
                    let c6 = client_v6.clone();
                    let cctx = cloud_ctx.clone();
                    let tm = Arc::clone(&trusted_meta);
                    let auth_rej_i = Arc::clone(&cloud_auth_rejected_flag);
                    let stun_cell_i = Arc::clone(&shared_stun_race);
                    let stun_ov_i = stun_override_arc.clone();
                    let cancel_i = cancel_rx_race.clone();
                    handles.push(tokio::spawn(async move {
                        let res = dial_single_target(
                            target,
                            c4,
                            c6,
                            cctx,
                            tm,
                            auth_rej_i,
                            telem_i,
                            stun_cell_i,
                            stun_ov_i,
                            initial_self_nat,
                            cancel_i,
                            start_cancel_gen,
                        )
                        .await;
                        let _ = tx_i.send(res).await;
                    }));
                }
                drop(tx);

                let mut collected: Vec<ProbedCandidate> = Vec::new();
                let mut finished = 0_usize;
                let mut grace_deadline: Option<Instant> = None;
                let mut cancelled = false;

                while finished < total_targets {
                    if *cancel_rx_race.borrow() != start_cancel_gen {
                        cancelled = true;
                        break;
                    }
                    let now = Instant::now();
                    let next_deadline = match grace_deadline {
                        Some(g) => g.min(overall_deadline),
                        None => overall_deadline,
                    };
                    if now >= next_deadline {
                        break;
                    }
                    let wait = next_deadline.saturating_duration_since(now);
                    tokio::select! {
                        _ = wait_cancel_gen(&mut cancel_rx_race, start_cancel_gen) => {
                            cancelled = true;
                            break;
                        }
                        recv_res = tokio::time::timeout(wait, rx.recv()) => {
                            match recv_res {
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
                    }
                }

                for h in &handles {
                    h.abort();
                }
                for h in handles {
                    let _ = tokio::time::timeout(Duration::from_millis(50), h).await;
                }
                while let Ok(item) = rx.try_recv() {
                    if let Some(cand) = item {
                        collected.push(cand);
                    }
                }
                if cancelled || *cancel_rx_race.borrow() != start_cancel_gen {
                    close_probed_candidates(collected, b"wakeup-cancelled");
                    return (None, true);
                }
                (select_probed_winner(collected), false)
            }
        });

        if let Some(&fresh_stun) = shared_stun.get() {
            self.last_nat_type = fresh_stun.nat_type;
            self.self_stun_cache = Some((Instant::now(), fresh_stun));
        }

        if was_cancelled {
            return Err(FfiError::Engine("P2P wakeup cancelled".to_owned()));
        }

        self.last_election_at = Some(Instant::now());

        // Zero-trust rule: if any cloud node rejected our Passport (`401`/`4002`/`4003`/`1008`),
        // verify authoritatively with `imehub /passport/refresh` (ONLY `imehub` 401 revokes Hub!).
        let mut refreshed_after_cloud_401 = false;
        let winner = if cloud_auth_rejected_flag.load(Ordering::Acquire) {
            if self.device_token.is_some() {
                refreshed_after_cloud_401 = self
                    .refresh_passport_from_imehub(
                        &mut cancel_rx,
                        start_cancel_gen,
                        Duration::from_millis(HUB_GET_PEERS_TIMEOUT_MS),
                    )
                    .unwrap_or(false);
            }
            match winner {
                Some(mut probed) => {
                    let is_relay = probed.info.channel == "RELAY";
                    let hub_revoked = self.device_token.is_none();
                    let still_pinned = !(is_relay && hub_revoked)
                        && self.trust_state.lock().ok().is_some_and(|guard| {
                            extract_peer_mldsa87_pubkey(&probed.conn)
                                .is_ok_and(|pk| guard.pinned_pubkeys.iter().any(|k| k == &pk))
                        });
                    if still_pinned {
                        Some(probed)
                    } else {
                        probed.conn.close(0u32.into(), b"hub-revoked");
                        if let Some(mut relay) = probed.relay.take() {
                            relay.shutdown();
                        }
                        None
                    }
                }
                None => None,
            }
        } else {
            winner
        };

        if *cancel_rx.borrow() != start_cancel_gen {
            if let Some(mut probed) = winner {
                probed.conn.close(0u32.into(), b"wakeup-cancelled");
                if let Some(mut relay) = probed.relay.take() {
                    relay.shutdown();
                }
            }
            return Err(FfiError::Engine("P2P wakeup cancelled".to_owned()));
        }

        if winner.is_none()
            && refreshed_after_cloud_401
            && allow_auth_retry
            && Instant::now() + Duration::from_millis(250) < overall_deadline
        {
            // Cloud node rejected stale/superseded Passport during `/punch` or `/relay/open`,
            // and `imehub` just issued a fresh Passport: retry ONCE inline without cooldown!
            self.cached_cloud_peers = None;
            return self.elect_and_connect_inner(true, stun_override_for_retry, false);
        }

        match winner {
            Some(probed) => self.install_probed_winner(probed),
            None => {
                self.cached_cloud_peers = None;
                let any_relay_timeout = target_telems
                    .iter()
                    .any(|t| t.relay_pair_timeout.load(Ordering::Acquire));
                let any_relay_unreachable = target_telems
                    .iter()
                    .any(|t| t.relay_unreachable.load(Ordering::Acquire));
                let any_stun_failed = target_telems
                    .iter()
                    .any(|t| t.stun_probe_failed.load(Ordering::Acquire));
                let any_punch = target_telems
                    .iter()
                    .any(|t| t.attempted_punch.load(Ordering::Acquire));
                let any_sym_skip = target_telems
                    .iter()
                    .any(|t| t.skipped_symmetric_nat.load(Ordering::Acquire));
                self.last_direct_fail_reason = if !had_online_compute && !has_local_lan {
                    "peer_offline"
                } else if any_relay_timeout {
                    "relay_pair_timeout"
                } else if any_relay_unreachable {
                    "relay_unreachable"
                } else if any_stun_failed {
                    "stun_blocked"
                } else if any_sym_skip || any_punch {
                    "symmetric_nat"
                } else {
                    "dial_failed"
                }
                .to_owned();
                self.record_dial_failure();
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
        self.close_all_relay_slots();
        self.client_v4.close();
        if let Some(c6) = self.client_v6.take() {
            c6.close();
        }
        self.identity_seed.zeroize();
        if let Some(tok) = &mut self.device_token {
            tok.zeroize();
        }
        if let Some(key) = &mut self.lan_discovery_key {
            key.zeroize();
        }
        if let Some(rt) = self.runtime.take() {
            if let Ok(owned) = Arc::try_unwrap(rt) {
                owned.shutdown_background();
            }
        }
    }
}

#[derive(Clone, Copy, Debug)]
struct CandidateStructMeta {
    is_whole: bool,
    is_full_coverage: bool,
    is_personal: bool,
    is_t9: bool,
    syllables: usize,
}

fn insert_meta_conservatively(
    map: &mut HashMap<String, CandidateStructMeta>,
    key: String,
    meta: CandidateStructMeta,
) {
    map.entry(key)
        .and_modify(|existing| {
            existing.is_whole |= meta.is_whole;
            existing.is_full_coverage |= meta.is_full_coverage;
            existing.is_personal |= meta.is_personal;
            existing.is_t9 &= meta.is_t9;
            existing.syllables = existing.syllables.min(meta.syllables);
        })
        .or_insert(meta);
}

#[derive(Clone, Debug)]
struct DetailedRankResponse {
    context_epoch: u64,
    generation: u64,
    model_id: String,
    model_version: String,
    /// `(orig_idx, text, remote_score)` sorted descending by `remote_score` (tie-broken by `orig_idx`).
    scored_candidates: Vec<(usize, String, f32)>,
}

const LEGACY_PEER_MAX_RANK_CANDIDATE_CHARS: usize = 8;
const REMOTE_NEURAL_SCORE_WEIGHT: f32 = 1.15;
/// Empirically calibrated on 516 real sentences with `primary-neural.onnx`: `5.0` nats under
/// length-aware anchoring soft-folds ~90% of true neural-cliff fragments (`暗组织间 6.66`,
/// `出现在就 6.15`, `一贯道一唐宋 7.16`, `喜欢神色调 >6.5`) while cutting colloquial false-folds
/// by 33% vs `4.5` and eliminating cross-length bias completely.
const REMOTE_NEURAL_CLIFF_DROP_NATS: f32 = 5.0;
/// Calibrated on 3,302 T9 sentences with 29.5M `primary-neural.onnx`: `6.0` nats soft-folds
/// T9 multi-word full-coverage noise (`is_t9 && is_full_coverage`) with lossless recall.
const REMOTE_T9_FULL_COV_CLIFF_DROP_NATS: f32 = 6.0;

fn neural_rank_weight_for_model(model_id: &str, model_version: &str) -> Option<f32> {
    match model_id {
        "cnime-host-neural" => Some(REMOTE_NEURAL_SCORE_WEIGHT),
        "cnime-host-neural-v2" => {
            if let Some(rest) = model_version.strip_prefix("2-w") {
                if let Ok(w) = rest.parse::<f32>() {
                    if w.is_finite() && (0.5..=5.0).contains(&w) {
                        return Some(w);
                    }
                }
            }
            Some(1.85)
        }
        _ => None,
    }
}

#[derive(Clone, Default)]
struct LastT9ExactSpans {
    locked: Vec<String>,
    digits: String,
    exact_spans: Vec<Vec<T9SyllableSpan>>,
}

#[derive(uniffi::Object)]
pub struct MobileImeSession {
    assets: Mutex<Stage1Assets>,
    /// Lock ordering: always acquire `assets` before `user_data` if both are needed.
    user_data: RwLock<MobileUserDataState>,
    /// Structural metadata from the latest local decode (`decode_local`/`decode_t9*`), used to
    /// gate neural cliff soft-folding strictly on non-whole / non-personal fragments
    /// (`syllables >= 3`) with 26-key full-coverage physical isolation.
    last_decode_meta: Mutex<HashMap<String, CandidateStructMeta>>,
    /// Cached exact T9 candidate syllable spans from the latest `decode_t9_constrained` call so
    /// `query_t9_slot_options` can order attested same-interval syllables in < 0.3ms without re-decoding.
    last_t9_exact_spans: Mutex<LastT9ExactSpans>,
    p2p: Mutex<Option<MobileP2pState>>,
    p2p_cancel_tx: Arc<tokio::sync::watch::Sender<u64>>,
    rank_cancel_tx: Arc<tokio::sync::watch::Sender<u64>>,
    has_p2p_peer: AtomicBool,
    traditional_output: AtomicBool,
    fuzzy_initials: AtomicBool,
    fuzzy_finals: AtomicBool,
    pending_lua: Arc<Mutex<Option<PendingLuaProposalFfi>>>,
    accepted_lua_script: Arc<Mutex<Option<String>>>,
    hub_unauthorized_token_sha384: Arc<Mutex<Option<String>>>,
    hub_credentials_update: Arc<Mutex<Option<Vec<u8>>>>,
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
        let (p2p_cancel_tx, _) = tokio::sync::watch::channel(0_u64);
        let (rank_cancel_tx, _) = tokio::sync::watch::channel(0_u64);
        Ok(Arc::new(Self {
            assets: Mutex::new(assets),
            user_data: RwLock::new(MobileUserDataState::default()),
            last_decode_meta: Mutex::new(HashMap::new()),
            last_t9_exact_spans: Mutex::new(LastT9ExactSpans::default()),
            p2p: Mutex::new(None),
            p2p_cancel_tx: Arc::new(p2p_cancel_tx),
            rank_cancel_tx: Arc::new(rank_cancel_tx),
            has_p2p_peer: AtomicBool::new(false),
            traditional_output: AtomicBool::new(false),
            fuzzy_initials: AtomicBool::new(false),
            fuzzy_finals: AtomicBool::new(false),
            pending_lua: Arc::new(Mutex::new(None)),
            accepted_lua_script: Arc::new(Mutex::new(None)),
            hub_unauthorized_token_sha384: Arc::new(Mutex::new(None)),
            hub_credentials_update: Arc::new(Mutex::new(None)),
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
        let mut peer_directory_peers = Vec::new();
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
            if peer.hub_only {
                peer_directory_peers.push(peer.clone());
            } else {
                local_pinned_pubkeys.push(pk);
                local_trusted_meta.push((fp, peer.device_id, peer.device_name.clone()));
            }
        }
        if trusted_keys.is_empty() && blob.device_token.is_none() && blob.passport.is_none() {
            return Err(FfiError::Engine(
                "no trusted P2P peer keys or Hub token configured".to_owned(),
            ));
        }
        let trimmed_addr = peer_addr.trim();
        let target: Option<SocketAddr> = if trimmed_addr.is_empty() {
            if blob.device_token.is_none()
                && blob.passport.is_none()
                && blob.trusted_peers.is_empty()
            {
                return Err(FfiError::Engine(
                    "peer_addr required without Hub token".to_owned(),
                ));
            }
            None
        } else {
            let parsed: SocketAddr = trimmed_addr
                .parse()
                .map_err(|e| FfiError::Engine(format!("invalid peer_addr: {e}")))?;
            if is_virtual_relay_addr(parsed) {
                return Err(FfiError::Engine(
                    "virtual relay address cannot be configured as peer_addr".to_owned(),
                ));
            }
            Some(parsed)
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
        let client_keys = Arc::new(ClientKeySet::embedded());
        let allow_dev = is_dev_loopback_hub_url(&hub_base_url);
        let verified_relay_map = load_active_relay_map(&blob, &client_keys, allow_dev).ok();

        let active_peer_ids: HashSet<[u8; 16]> = trusted_meta.iter().map(|(_, id, _)| *id).collect();
        let cached_lan_addrs: Vec<CachedLanPeerAddrs> = blob
            .cached_lan_addrs
            .iter()
            .filter(|c| c.device_id != blob.device_id && active_peer_ids.contains(&c.device_id))
            .cloned()
            .collect();

        self.cancel_p2p_wakeup();
        let mut slot = self
            .p2p
            .lock()
            .map_err(|_| FfiError::Engine("p2p mutex poisoned".to_owned()))?;
        *slot = Some(MobileP2pState {
            runtime: Some(Arc::new(runtime)),
            local_device_id: blob.device_id,
            local_device_id_hex: encode_hex(&blob.device_id),
            identity_seed: blob.mldsa87_seed,
            revoked_peer_ids,
            revoked_pubkey_sha384,
            local_pinned_pubkeys,
            local_trusted_meta,
            peer_directory_peers,
            trust_state,
            trusted_meta: Arc::new(trusted_meta),
            client_v4: Arc::new(client_v4),
            client_v6: client_v6.map(Arc::new),
            peer_addr: target,
            extra_lan_addrs: Vec::new(),
            cached_lan_addrs,
            hub_base_url,
            hub_client,
            client_keys,
            fallback_relay_map_url: DEFAULT_FALLBACK_RELAY_MAP_URL.to_owned(),
            device_token: blob.device_token,
            user_id: blob.user_id,
            user_epoch: blob.user_epoch,
            dir_seq: blob.dir_seq,
            peer_directory_sha384: blob.peer_directory_sha384.clone(),
            lan_discovery_key: blob.lan_discovery_key,
            passport: blob.passport.clone().map(Zeroizing::new),
            passport_expires_at_unix: blob.passport_expires_at_unix,
            passport_refreshed_at_unix: blob.passport_refreshed_at_unix,
            relay_map: verified_relay_map,
            relay_map_envelope: blob.relay_map_envelope.clone(),
            relay_map_seq: blob.relay_map_seq,
            relay_map_sha384: blob.relay_map_sha384.clone(),
            conn: None,
            active_relay: None,
            active_peer: None,
            peer_max_rank_candidate_chars: None,
            active_relay_node_url: None,
            last_nat_type: NatType::Unknown,
            self_stun_cache: None,
            consecutive_timeouts: 0,
            consecutive_dial_failures: 0,
            last_election_at: None,
            cooldown_until: None,
            cached_cloud_peers: None,
            last_direct_fail_reason: String::new(),
            hub_unauthorized_token_sha384: Arc::clone(&self.hub_unauthorized_token_sha384),
            hub_credentials_update: Arc::clone(&self.hub_credentials_update),
            cancel_tx: Arc::clone(&self.p2p_cancel_tx),
            rank_cancel_tx: Arc::clone(&self.rank_cancel_tx),
            pending_lua: Arc::clone(&self.pending_lua),
            clipboard_sync_enabled: Arc::clone(&self.clipboard_sync_enabled),
            incoming_clipboard: Arc::clone(&self.incoming_clipboard),
            listener_task: None,
            datagram_rx_task: None,
            datagram_waiters: Arc::new(Mutex::new(HashMap::new())),
            #[cfg(test)]
            enable_l0_lan_probe_in_test: false,
            #[cfg(test)]
            test_l0_probe_dest: None,
        });
        self.has_p2p_peer.store(true, Ordering::Release);
        Ok(())
    }

    pub fn add_lan_peer_candidates(&self, addrs: Vec<String>) {
        if let Ok(mut slot) = self.p2p.lock() {
            if let Some(state) = slot.as_mut() {
                for raw in addrs {
                    if let Ok(addr) = raw.trim().parse::<SocketAddr>() {
                        if !is_virtual_relay_addr(addr)
                            && Some(addr) != state.peer_addr
                            && !state.extra_lan_addrs.contains(&addr)
                        {
                            state.extra_lan_addrs.push(addr);
                        }
                    }
                }
            }
        }
    }

    pub fn active_peer_info(&self) -> Option<ActivePeerInfoFfi> {
        self.p2p.lock().ok().and_then(|slot| {
            slot.as_ref().and_then(|s| {
                s.conn
                    .as_ref()
                    .is_some_and(|c| c.close_reason().is_none())
                    .then(|| s.active_peer.clone())
                    .flatten()
            })
        })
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
        state.consecutive_dial_failures = 0;
        state.cooldown_until = None;
        state.cached_cloud_peers = None;
        state.elect_and_connect(true).is_ok()
    }

    pub fn has_configured_peer(&self) -> bool {
        self.has_p2p_peer.load(Ordering::Acquire)
    }

    /// Lock-free cancellation signal for any in-flight `wakeup_peer()` / `elect_and_connect()`.
    /// Safe to call directly from the UI thread (e.g. entering a password field) without waiting
    /// on the `p2p` mutex.
    pub fn cancel_p2p_wakeup(&self) {
        self.p2p_cancel_tx
            .send_modify(|gen| *gen = gen.wrapping_add(1));
    }

    /// Lock-free cancellation signal for any in-flight `request_remote_rerank*` wait.
    pub fn cancel_remote_rerank(&self) {
        self.rank_cancel_tx
            .send_modify(|gen| *gen = gen.wrapping_add(1));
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

    /// User-triggered immediate reconnect: bypasses reconnect cooldown backoff, invalidates cached
    /// Hub peer snapshots, resets consecutive dial failures, and dials immediately.
    pub fn wakeup_peer_force(&self) -> bool {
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
        if state
            .conn
            .as_ref()
            .is_some_and(|existing| existing.close_reason().is_none())
        {
            return true;
        }
        state.cooldown_until = None;
        state.consecutive_dial_failures = 0;
        state.cached_cloud_peers = None;
        state.ensure_connected(true).is_ok()
    }

    /// Remaining milliseconds in the active P2P reconnect backoff window (0 if ready to dial now).
    pub fn p2p_reconnect_cooldown_ms(&self) -> u64 {
        let Ok(slot) = self.p2p.lock() else {
            return 0;
        };
        let Some(state) = slot.as_ref() else {
            return 0;
        };
        state.cooldown_until.map_or(0, |until| {
            u64::try_from(until.saturating_duration_since(Instant::now()).as_millis())
                .unwrap_or(u64::MAX)
        })
    }

    /// Returns the last whitelisted direct-connect / dial failure reason slug (e.g. `peer_offline`,
    /// `relay_pair_timeout`, `stun_blocked`, `symmetric_nat`, `lan_timeout`, `dial_failed`).
    /// Strictly returns empty string on `Password` fields or `RunMode::LocalOnly`.
    pub fn last_direct_fail_reason(&self, input_class: InputFieldClass) -> String {
        if input_class == InputFieldClass::Password {
            return String::new();
        }
        let mode = self.mode.lock().map(|g| *g).unwrap_or(RunMode::LocalOnly);
        if mode == RunMode::LocalOnly {
            return String::new();
        }
        let Ok(slot) = self.p2p.lock() else {
            return String::new();
        };
        slot.as_ref()
            .map(|p2p| p2p.last_direct_fail_reason.clone())
            .unwrap_or_default()
    }

    /// Best-effort Phase 2 diagnostic beacon (`POST /api/v1/ime/link-state`) so `imehub` can
    /// render verified direct P2P links (`LAN`/`IPv6`/`STUN` + RTT) and offline/fallback reasons.
    /// Strictly enforces `SAFE-001`: returns `false` with ZERO network traffic on `Password`
    /// fields or `RunMode::LocalOnly`, and drops the `p2p` mutex before performing HTTP I/O.
    pub fn report_link_state_beacon(
        &self,
        input_class: InputFieldClass,
        state: String,
        direct_fail_reason: String,
    ) -> bool {
        if input_class == InputFieldClass::Password {
            return false;
        }
        let mode = self.mode.lock().map(|g| *g).unwrap_or(RunMode::LocalOnly);
        if mode == RunMode::LocalOnly {
            return false;
        }
        let clean_state = state.trim();
        if !matches!(
            clean_state,
            "connected" | "connecting" | "offline" | "sleeping"
        ) {
            return false;
        }

        let snapshot = {
            let Ok(mut slot) = self.p2p.lock() else {
                return false;
            };
            let Some(p2p) = slot.as_mut() else {
                return false;
            };
            let Some(passport) = p2p.passport.clone() else {
                return false;
            };
            let node_url = p2p
                .active_relay_node_url
                .clone()
                .or_else(|| {
                    p2p.ensure_relay_map().and_then(|rm| {
                        rm.sorted_nodes()
                            .first()
                            .map(|n| n.signal_base_url.clone())
                    })
                });
            let Some(sig_url) = node_url else {
                return false;
            };
            let Ok(node_client) =
                RelayNodeClient::new_with_timeout(&sig_url, HUB_CLIENT_SHORT_TIMEOUT)
            else {
                return false;
            };
            let active = p2p
                .conn
                .as_ref()
                .is_some_and(|c| c.close_reason().is_none())
                .then(|| p2p.active_peer.clone())
                .flatten();
            let (target_id, channel, rtt_ms) = if clean_state == "connected" {
                let Some(info) = active.filter(|i| !i.channel.trim().is_empty()) else {
                    // Never emit a malformed `{state:"connected", channel:""}` beacon if the socket dropped mid-flight.
                    return false;
                };
                let parsed = parse_uuid_bytes(&info.device_id_hex)
                    .ok()
                    .filter(|id| *id != [0_u8; 16]);
                (parsed, info.channel, info.rtt_ms)
            } else {
                (None, String::new(), 0)
            };
            let trimmed_reason = direct_fail_reason.trim();
            let reason = if !trimmed_reason.is_empty() {
                trimmed_reason.to_owned()
            } else if (clean_state == "connected" && channel != "RELAY")
                || clean_state == "sleeping"
            {
                String::new()
            } else {
                p2p.last_direct_fail_reason.clone()
            };
            let nat_type = p2p.last_nat_type;
            (node_client, passport, target_id, channel, rtt_ms, reason, nat_type)
        };

        let (node_client, passport, target_id, channel, rtt_ms, reason, nat_type) = snapshot;
        match node_client.report_link_state(
            &passport,
            target_id.as_ref(),
            clean_state,
            &channel,
            rtt_ms,
            &reason,
            nat_type,
        ) {
            Ok(()) => true,
            Err(err) => {
                if err.is_unauthorized() {
                    if let Ok(mut slot) = self.p2p.lock() {
                        if let Some(p2p) = slot.as_mut() {
                            let mut cancel_rx = p2p.cancel_tx.subscribe();
                            let start_gen = *cancel_rx.borrow();
                            let _ = p2p.refresh_passport_from_imehub(
                                &mut cancel_rx,
                                start_gen,
                                Duration::from_millis(HUB_GET_PEERS_TIMEOUT_MS),
                            );
                        }
                    }
                }
                false
            }
        }
    }

    pub fn notify_network_changed(&self) {
        if let Ok(mut slot) = self.p2p.lock() {
            if let Some(state) = slot.as_mut() {
                state.cooldown_until = None;
                state.consecutive_dial_failures = 0;
                state.cached_cloud_peers = None;
                state.last_direct_fail_reason.clear();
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

        let chunks_b64 = self.export_local_crdt_chunks_b64()?;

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
            match perform_crdt_sync_bi_stream(rt, &conn, &chunks_b64) {
                Ok(Ok(res)) => res,
                Ok(Err(msg)) => {
                    state.close_active_conn(b"sync-error");
                    return Err(FfiError::Engine(msg));
                }
                Err(()) => {
                    state.close_active_conn(b"sync-timeout");
                    return Err(FfiError::Engine("user data sync timeout".to_owned()));
                }
            }
        };

        let local_changed = self.apply_incoming_crdt_chunks(&incoming)?;
        Ok(local_changed || remote_changed)
    }

    /// Background automatic CRDT sync entry point (called from `onFinishInputView`).
    /// Strictly skips with zero serialization and zero network I/O when in `LOCAL_ONLY`,
    /// disconnected, or connected via Tier-4 `RELAY`. Performs a pre-export check and a
    /// post-export re-check (both `self.mode` and `live_direct_connection`) under lock to
    /// eliminate mode/channel-switch TOCTOU races.
    pub fn sync_user_data_auto_direct_only(&self) -> Result<AutoCrdtSyncOutcomeFfi, FfiError> {
        self.sync_user_data_auto_direct_only_with_hook(|| {})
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

    /// Pops any pending refreshed `Passport` / `PeerDirectory` / `RelayMap` / authenticated LAN
    /// address cache delta so Kotlin can atomically persist it via `merge_hub_credentials_update`.
    pub fn take_hub_credentials_update_json(&self) -> Option<Vec<u8>> {
        self.hub_credentials_update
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
        self.cancel_p2p_wakeup();
        if let Ok(mut slot) = self.p2p.lock() {
            if let Some(state) = slot.as_mut() {
                state.close_active_conn(b"idle-sleep");
                state.close_all_relay_slots();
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
        if is_virtual_relay_addr(target) {
            return Err(FfiError::Engine(
                "virtual relay address cannot be configured as peer_addr".to_owned(),
            ));
        }
        let mut slot = self
            .p2p
            .lock()
            .map_err(|_| FfiError::Engine("p2p mutex poisoned".to_owned()))?;
        if let Some(state) = slot.as_mut() {
            state.cooldown_until = None;
            state.consecutive_dial_failures = 0;
            if state.peer_addr != Some(target) {
                state.close_active_conn(b"addr-refreshed");
                state.peer_addr = Some(target);
            }
        }
        Ok(())
    }

    pub fn clear_p2p_peer(&self) {
        self.cancel_p2p_wakeup();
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
        let mut base_rows: Vec<CandidateRow> = Vec::new();
        let mut decoded_meta = HashMap::<String, CandidateStructMeta>::new();
        let mut record_meta = |cand: &Candidate, personal: &HashSet<u64>| {
            let syls = cand.pinyin.split_ascii_whitespace().count();
            let meta = CandidateStructMeta {
                is_whole: cand.terms.len() == 1,
                is_full_coverage: syls > 0 && cand.lexical_coverage.covered_syllables >= syls,
                is_personal: personal.contains(&cand.stable_id),
                is_t9: false,
                syllables: syls,
            };
            insert_meta_conservatively(&mut decoded_meta, cand.term.clone(), meta);
            if traditional {
                insert_meta_conservatively(
                    &mut decoded_meta,
                    ime_script_convert::display(&cand.term, true),
                    meta,
                );
            }
        };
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
                            if !base_rows.iter().any(|row| row.text == cand.term) {
                                record_meta(cand, &personal);
                                base_rows.push(CandidateRow {
                                    text: cand.term.clone(),
                                    pinyin: cand.pinyin.clone(),
                                    consumed: whole_consumed,
                                    is_tail_completion: false,
                                    score_milli: score_to_milli(cand.base_log_score() as f32),
                                    syllable_spans: Vec::new(),
                                });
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
                                if !base_rows.iter().any(|row| row.text == cand.term) {
                                    if consumed == whole_consumed {
                                        record_meta(&cand, &personal);
                                    }
                                    let score_milli = score_to_milli(cand.base_log_score() as f32);
                                    base_rows.push(CandidateRow {
                                        text: cand.term,
                                        pinyin: cand.pinyin,
                                        consumed,
                                        is_tail_completion: false,
                                        score_milli,
                                        syllable_spans: Vec::new(),
                                    });
                                }
                            }
                            // When fuzzy pinyin is opted in and exact won Top-1, re-attach any
                            // fuzzy alternatives merged into `resolution.candidates` that
                            // `rank_and_format` filtered out for not strictly matching `engine_input`.
                            if fuzzy_initials || fuzzy_finals {
                                let fuzzy_alts: Vec<CandidateRow> = resolution
                                    .candidates
                                    .iter()
                                    .filter(|cand| {
                                        !pinyin_matches_raw_input(&cand.pinyin, engine_input)
                                            && !base_rows.iter().any(|row| row.text == cand.term)
                                    })
                                    .take(4)
                                    .map(|cand| CandidateRow {
                                        text: cand.term.clone(),
                                        pinyin: cand.pinyin.clone(),
                                        consumed: whole_consumed,
                                        is_tail_completion: false,
                                        score_milli: score_to_milli(cand.base_log_score() as f32),
                                        syllable_spans: Vec::new(),
                                    })
                                    .collect();
                                if !fuzzy_alts.is_empty() {
                                    let insert_at = base_rows
                                        .iter()
                                        .take_while(|row| row.consumed == whole_consumed)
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
                                if !base_rows.iter().any(|row| row.text == cand.term) {
                                    let score_milli = score_to_milli(cand.base_log_score() as f32);
                                    base_rows.push(CandidateRow {
                                        text: cand.term,
                                        pinyin: cand.pinyin,
                                        consumed: whole_consumed,
                                        is_tail_completion: false,
                                        score_milli,
                                        syllable_spans: Vec::new(),
                                    });
                                }
                            }
                        }
                    }
                }
            }
        }
        if base_rows.is_empty() && !raw_pinyin.is_empty() {
            base_rows.push(CandidateRow {
                text: raw_pinyin.clone(),
                pinyin: String::new(),
                consumed: engine_input.len(),
                is_tail_completion: false,
                score_milli: None,
                syllable_spans: Vec::new(),
            });
        }
        if let Ok(mut meta_guard) = self.last_decode_meta.lock() {
            *meta_guard = decoded_meta;
        }
        let candidates = apply_script_display_to_candidates(
            self.apply_rules_keeping_consumed_and_tail(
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
        self.decode_t9_constrained(locked_syllables, digits, Vec::new(), left_context, limit)
    }

    /// Runs constrained Chinese 9-key (T9) decoding with arbitrary pure `'2'..'9'` digit-interval
    /// constraints (`T9SlotConstraint`), enforcing constraint consistency across graph edges,
    /// `user_data` personal terms (`SA-185-04`), and outputting per-candidate `syllable_spans`.
    pub fn decode_t9_constrained(
        &self,
        locked_syllables: Vec<String>,
        digits: String,
        constraints: Vec<T9SlotConstraint>,
        left_context: String,
        limit: u32,
    ) -> Result<T9DecodeResult, FfiError> {
        let lim = usize::try_from(limit).unwrap_or(16).clamp(1, 32);
        let model_left = ime_script_convert::model_context(&left_context);
        let traditional = self.traditional_output.load(Ordering::Acquire);
        let clean_locked = clean_t9_locked_syllables(locked_syllables);
        let clean_digits = clean_t9_digits_input(&digits);
        // Preserve a single trailing `'` so `ime-pinyin::T9Trie` closes the final syllable
        // and suppresses `TailCompletion` edges, keeping `total_units` 1:1 with `consumed_digits_bytes`.
        let engine_digits = clean_digits.as_str();
        let pure_digit_len = engine_digits
            .bytes()
            .filter(|b| (b'2'..=b'9').contains(b))
            .count();
        let has_digits = pure_digit_len > 0;
        let total_units = clean_locked.len() + engine_digits.len();
        let core_constraints = normalize_t9_constraints(&constraints, pure_digit_len);

        let mut normalized_pinyin = String::new();
        let mut pinyin_display = String::new();
        let mut sidebar = Vec::<T9SidebarItem>::new();
        let mut base_rows = Vec::<CandidateRow>::new();
        let mut matched_digits_bytes = 0_u32;
        let mut t9_penalties = BTreeMap::<String, f32>::new();
        let mut t9_has_zero_pen_exact = false;
        let mut decoded_meta = HashMap::<String, CandidateStructMeta>::new();
        let mut record_t9_meta = |cand: &Candidate, personal: &HashSet<u64>| {
            let syls = cand.pinyin.split_ascii_whitespace().count();
            let meta = CandidateStructMeta {
                is_whole: cand.terms.len() == 1,
                is_full_coverage: syls > 0 && cand.lexical_coverage.covered_syllables >= syls,
                is_personal: personal.contains(&cand.stable_id),
                is_t9: true,
                syllables: syls,
            };
            insert_meta_conservatively(&mut decoded_meta, cand.term.clone(), meta);
            if traditional {
                insert_meta_conservatively(
                    &mut decoded_meta,
                    ime_script_convert::display(&cand.term, true),
                    meta,
                );
            }
        };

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
            if let Ok(mut t9) = decoder.resolve_t9_constrained(
                lexicon,
                &clean_locked,
                engine_digits,
                &core_constraints,
                lim,
                16,
                T9Weights::default(),
            ) {
                matched_digits_bytes = u32::try_from(t9.consumed_digits_bytes).unwrap_or(u32::MAX);
                sidebar = t9
                    .sidebar
                    .into_iter()
                    .map(|item| T9SidebarItem {
                        syllable: item.syllable,
                        consumed_digits: item.consumed_digits,
                        kind: match item.kind {
                            CoreT9SidebarKind::FullSyllable => T9SidebarKind::FullSyllable,
                            CoreT9SidebarKind::DigraphInitial => T9SidebarKind::DigraphInitial,
                            CoreT9SidebarKind::SingleInitial => T9SidebarKind::SingleInitial,
                        },
                    })
                    .collect();

                let mut resolution_opt = t9.resolution.take();
                if resolution_opt.is_none() || t9.consumed_digits_bytes < engine_digits.len() {
                    let has_direct_user = active_user
                        .query_t9_digits(engine_digits, &clean_locked, 16, false)
                        .is_ok_and(|v| {
                            v.iter().any(|r| {
                                user_reading_satisfies_constraints(
                                    &r.entry.pinyin,
                                    clean_locked.len(),
                                    pure_digit_len,
                                    &core_constraints,
                                )
                            })
                        })
                        || active_user
                            .query_t9_jianpin(engine_digits, &clean_locked, 16, false)
                            .is_ok_and(|v| {
                                v.iter().any(|r| {
                                    user_reading_satisfies_constraints(
                                        &r.entry.pinyin,
                                        clean_locked.len(),
                                        pure_digit_len,
                                        &core_constraints,
                                    )
                                })
                            });
                    if has_direct_user {
                        t9.consumed_digits_bytes = engine_digits.len();
                        t9.has_exact_paths = false;
                        t9.recall_candidates.clear();
                        t9.path_penalties.clear();
                        t9.path_priors.clear();
                        t9.path_is_tail.clear();
                        t9.path_raw_ends.clear();
                        t9.path_digit_ends.clear();
                        matched_digits_bytes =
                            u32::try_from(t9.consumed_digits_bytes).unwrap_or(u32::MAX);
                        resolution_opt = Some(CandidateResolution {
                            consumed_input_bytes: engine_digits.len(),
                            candidates: Vec::new(),
                            kind: ime_lexicon::CandidateResolutionKind::Decoded,
                            correction: None,
                            correction_cost: 0,
                            correction_count: 0,
                        });
                    }
                }
                if let Some(mut resolution) = resolution_opt {
                    let full_units = clean_locked.len() + t9.consumed_digits_bytes;
                    let matched_digits_slice =
                        &engine_digits[..t9.consumed_digits_bytes.min(engine_digits.len())];
                    let matched_pure_digit_len = matched_digits_slice
                        .bytes()
                        .filter(|b| (b'2'..=b'9').contains(b))
                        .count();
                    let bucket = current_learning_time_bucket();
                    let personal = merge_t9_user_terms_into_resolution(
                        &active_user,
                        &clean_locked,
                        matched_digits_slice,
                        matched_pure_digit_len,
                        &core_constraints,
                        t9.has_exact_paths,
                        &mut resolution,
                        &mut t9.path_penalties,
                        &mut t9.path_is_tail,
                    )
                    .unwrap_or_default();
                    if !resolution.candidates.is_empty() {
                        let personal_first = resolution.candidates.first().is_some_and(|c| {
                            !t9.path_is_tail.get(&c.pinyin).copied().unwrap_or(false)
                                && personal.contains(&c.stable_id)
                        });
                        normalized_pinyin = resolution
                            .candidates
                            .iter()
                            .find(|c| !t9.path_is_tail.get(&c.pinyin).copied().unwrap_or(false))
                            .unwrap_or(&resolution.candidates[0])
                            .pinyin
                            .clone();

                        let baseline_rows: Vec<(Candidate, usize)> = resolution
                            .candidates
                            .iter()
                            .map(|c| (c.clone(), full_units))
                            .collect();
                        if let Ok(mut formatted) = rank_t9_candidates(T9EngineRequest {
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
                            path_priors: &t9.path_priors,
                            path_is_tail: &t9.path_is_tail,
                            path_raw_ends: &t9.path_raw_ends,
                            locked_syllable_count: clean_locked.len(),
                            has_exact_paths: t9.has_exact_paths,
                            full_consumed_units: full_units,
                            limit: lim,
                            weights: EngineWeights::default(),
                            locks_first: personal_first,
                        }) {
                            // Collect ALL exact full-input candidate slots (including #6..#16
                            // beyond stratified #4/#5 early prefixes) so personalization acts on
                            // the full pool while preserving early-prefix positions.
                            let exact_slots: Vec<usize> = formatted
                                .iter()
                                .enumerate()
                                .filter_map(|(i, row)| {
                                    (!row.is_tail_completion && row.consumed_units == full_units)
                                        .then_some(i)
                                })
                                .collect();
                            if !exact_slots.is_empty() {
                                let mut exact_rows: Vec<ime_engine::T9RankedCandidate> =
                                    exact_slots.iter().map(|&i| formatted[i].clone()).collect();
                                if let Some(own_idx) = exact_rows
                                    .iter()
                                    .position(|row| personal.contains(&row.candidate.stable_id))
                                {
                                    if own_idx > 0 {
                                        let own = exact_rows.remove(own_idx);
                                        exact_rows.insert(0, own);
                                    }
                                } else {
                                    let fallback_py = exact_rows
                                        .first()
                                        .filter(|row| !row.candidate.pinyin.is_empty())
                                        .map_or_else(
                                            || normalized_pinyin.replace(' ', ""),
                                            |row| row.candidate.pinyin.replace(' ', ""),
                                        );
                                    let mut exact_tuples: Vec<(Candidate, usize)> = exact_rows
                                        .into_iter()
                                        .map(|row| (row.candidate, row.consumed_units))
                                        .collect();
                                    let tokens =
                                        ContextFeaturesV2::extract(&model_left).units().to_vec();
                                    apply_mobile_personalization(
                                        &mut exact_tuples,
                                        full_units,
                                        &fallback_py,
                                        &model_left,
                                        &tokens,
                                        &active_user,
                                        bucket,
                                    );
                                    exact_rows = exact_tuples
                                        .into_iter()
                                        .map(|(candidate, consumed_units)| {
                                            ime_engine::T9RankedCandidate {
                                                candidate,
                                                consumed_units,
                                                is_tail_completion: false,
                                            }
                                        })
                                        .collect();
                                }
                                for (slot, row) in exact_slots.into_iter().zip(exact_rows) {
                                    formatted[slot] = row;
                                }
                            }

                            if let Some(first_exact) = formatted
                                .iter()
                                .find(|row| {
                                    !row.is_tail_completion
                                        && row.consumed_units == full_units
                                        && !row.candidate.pinyin.is_empty()
                                })
                                .or_else(|| {
                                    formatted.first().filter(|row| {
                                        row.consumed_units == full_units
                                            && !row.candidate.pinyin.is_empty()
                                    })
                                })
                            {
                                normalized_pinyin = first_exact.candidate.pinyin.clone();
                            }
                            for row in formatted {
                                if !base_rows.iter().any(|existing| existing.text == row.candidate.term)
                                {
                                    if !row.is_tail_completion && row.consumed_units == full_units {
                                        record_t9_meta(&row.candidate, &personal);
                                    }
                                    let score_milli =
                                        score_to_milli(row.candidate.base_log_score() as f32);
                                    let row_pure_digits = if row.consumed_units <= clean_locked.len()
                                    {
                                        0
                                    } else {
                                        let raw_bytes = (row.consumed_units - clean_locked.len())
                                            .min(engine_digits.len());
                                        engine_digits[..raw_bytes]
                                            .bytes()
                                            .filter(|b| (b'2'..=b'9').contains(b))
                                            .count()
                                    };
                                    let syllable_spans = reading_syllable_spans(
                                        &row.candidate.pinyin,
                                        clean_locked.len(),
                                        row_pure_digits,
                                        &t9.path_digit_ends,
                                        &t9.path_penalties,
                                        &t9.path_is_tail,
                                    );
                                    base_rows.push(CandidateRow {
                                        text: row.candidate.term,
                                        pinyin: row.candidate.pinyin,
                                        consumed: row.consumed_units,
                                        is_tail_completion: row.is_tail_completion,
                                        score_milli,
                                        syllable_spans,
                                    });
                                }
                            }
                        }
                        if base_rows.is_empty() {
                            for cand in resolution.candidates {
                                if !base_rows.iter().any(|existing| existing.text == cand.term) {
                                    let is_tail =
                                        t9.path_is_tail.get(&cand.pinyin).copied().unwrap_or(false);
                                    if !is_tail {
                                        record_t9_meta(&cand, &personal);
                                    }
                                    let score_milli = score_to_milli(cand.base_log_score() as f32);
                                    let syllable_spans = reading_syllable_spans(
                                        &cand.pinyin,
                                        clean_locked.len(),
                                        matched_pure_digit_len,
                                        &t9.path_digit_ends,
                                        &t9.path_penalties,
                                        &t9.path_is_tail,
                                    );
                                    base_rows.push(CandidateRow {
                                        text: cand.term,
                                        pinyin: cand.pinyin,
                                        consumed: full_units,
                                        is_tail_completion: is_tail,
                                        score_milli,
                                        syllable_spans,
                                    });
                                }
                            }
                        }

                        if !normalized_pinyin.is_empty() {
                            let base_disp = normalized_pinyin.replace(' ', "'");
                            pinyin_display = if t9.consumed_digits_bytes < engine_digits.len() {
                                format!("{base_disp}'{}", &engine_digits[t9.consumed_digits_bytes..])
                            } else if engine_digits.ends_with('\'') && !base_disp.ends_with('\'') {
                                format!("{base_disp}'")
                            } else {
                                base_disp
                            };
                        }
                    }
                }
                t9_has_zero_pen_exact = t9.has_exact_paths
                    && t9.path_penalties.iter().any(|(k, &p)| {
                        p <= 0.01 && !t9.path_is_tail.get(k).copied().unwrap_or(false)
                    });
                t9_penalties = t9.path_penalties;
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
                base_rows.push(CandidateRow {
                    text: fallback,
                    pinyin: String::new(),
                    consumed: total_units,
                    is_tail_completion: false,
                    score_milli: None,
                    syllable_spans: Vec::new(),
                });
            }
        }

        if let Ok(mut meta_guard) = self.last_decode_meta.lock() {
            *meta_guard = decoded_meta;
        }
        let lua_raw = if !normalized_pinyin.is_empty() {
            normalized_pinyin.replace(' ', "")
        } else {
            clean_digits.replace('\'', "")
        };
        let candidates = apply_script_display_to_candidates(
            self.apply_rules_keeping_consumed_and_tail(
                &lua_raw,
                &model_left,
                &base_rows,
                total_units,
            )?,
            traditional,
        );
        let is_counted_exact = |c: &FfiCandidate| {
            !c.is_tail_completion
                && c.consumed_bytes == 0
                && !c.pinyin.is_empty()
                && (!t9_has_zero_pen_exact
                    || t9_penalties.get(&c.pinyin).copied().unwrap_or(0.0) <= 0.01)
        };
        if let Ok(mut spans_guard) = self.last_t9_exact_spans.lock() {
            let exact_spans = candidates
                .iter()
                .filter(|c| is_counted_exact(c) && !c.syllable_spans.is_empty())
                .map(|c| c.syllable_spans.clone())
                .collect();
            *spans_guard = LastT9ExactSpans {
                locked: clean_locked,
                digits: clean_digits,
                exact_spans,
            };
        }
        let exact_candidate_count =
            u32::try_from(candidates.iter().filter(|c| is_counted_exact(c)).count())
                .unwrap_or(u32::MAX);
        let distinct_exact_readings: HashSet<&str> = candidates
            .iter()
            .filter(|c| is_counted_exact(c))
            .map(|c| c.pinyin.as_str())
            .collect();
        let has_ambiguous_readings = distinct_exact_readings.len() >= 2;
        Ok(T9DecodeResult {
            pinyin_display,
            normalized_pinyin,
            sidebar,
            candidates,
            exact_candidate_count,
            matched_digits_bytes,
            has_ambiguous_readings,
        })
    }

    /// Fast (< 0.3ms) two-tier query of reachable full-syllable options for a focused T9 digit
    /// interval `[pill_start_digit, pill_end_digit)`, without re-running full decoding or P2P I/O.
    pub fn query_t9_slot_options(
        &self,
        locked_syllables: Vec<String>,
        digits: String,
        constraints: Vec<T9SlotConstraint>,
        pill_start_digit: u32,
        pill_end_digit: u32,
    ) -> Result<Vec<T9SlotOption>, FfiError> {
        let Ok(pill_start) = usize::try_from(pill_start_digit) else {
            return Ok(Vec::new());
        };
        let Ok(pill_end) = usize::try_from(pill_end_digit) else {
            return Ok(Vec::new());
        };
        if pill_start >= pill_end {
            return Ok(Vec::new());
        }
        let clean_locked = clean_t9_locked_syllables(locked_syllables);
        let clean_digits = clean_t9_digits_input(&digits);
        let pure_digit_len = clean_digits
            .bytes()
            .filter(|b| (b'2'..=b'9').contains(b))
            .count();
        if pure_digit_len == 0 || pill_end > pure_digit_len {
            return Ok(Vec::new());
        }
        let core_constraints = normalize_t9_constraints(&constraints, pure_digit_len);
        let attested = self
            .last_t9_exact_spans
            .lock()
            .ok()
            .map(|cache| {
                let mut seen = HashSet::<String>::new();
                let mut ordered = Vec::<String>::new();
                if cache.locked == clean_locked && cache.digits == clean_digits {
                    for spans in &cache.exact_spans {
                        for span in spans {
                            if span.start_digit == pill_start_digit
                                && span.end_digit == pill_end_digit
                                && seen.insert(span.syllable.clone())
                            {
                                ordered.push(span.syllable.clone());
                            }
                        }
                    }
                }
                ordered
            })
            .unwrap_or_default();

        let assets = self
            .assets
            .lock()
            .map_err(|_| FfiError::Engine("assets mutex poisoned".to_owned()))?;
        let options = assets
            .lexicon
            .query_t9_slot_options(
                &clean_digits,
                &core_constraints,
                pill_start,
                pill_end,
                &attested,
                T9Weights::default(),
            )
            .map_err(|e| FfiError::Engine(format!("query_t9_slot_options: {e}")))?;
        Ok(options
            .into_iter()
            .map(|opt| T9SlotOption {
                start_digit: u32::try_from(opt.start_digit).unwrap_or(u32::MAX),
                end_digit: u32::try_from(opt.end_digit).unwrap_or(u32::MAX),
                syllable: opt.syllable,
                is_cross_boundary: opt.is_cross_boundary,
            })
            .collect())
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

        let with_ctx = !left_context.is_empty();
        let (is_trusted_dict_entry, rejected_matches_reading, is_lexicon_non_default, bucket_rival_ids) = self
            .assets
            .lock()
            .ok()
            .map(|guard| {
                let rows = guard
                    .lexicon
                    .query_dictionary_key(&effective_pinyin, 64)
                    .ok();
                let trusted = rows.as_ref().is_some_and(|rows| {
                    rows.iter()
                        .any(|c| c.term == candidate_text && c.source_role.is_trusted())
                });
                // Without left context there is no contextual promotion, so selecting a reading's
                // non-default trusted entry implies an explicit non-default pick; with left context
                // and `rejected_top_text == None`, the candidate may already be our contextual
                // default Top-1 (e.g. `史记高祖 + benji -> 本纪`), so never treat it as an override.
                let non_default = !with_ctx
                    && rows.as_ref().is_some_and(|rows| {
                        rows.iter()
                            .find(|c| c.source_role.is_trusted())
                            .is_some_and(|top| top.term != candidate_text)
                    });
                let rival_ids: Vec<u64> = rows
                    .as_ref()
                    .map(|rows| {
                        rows.iter()
                            .filter(|c| c.term != candidate_text)
                            .take(16)
                            .map(|c| stable_candidate_id(&c.term, &effective_pinyin))
                            .collect()
                    })
                    .unwrap_or_default();
                let rejected_ok = match rejected_top_text.as_deref() {
                    Some(rejected) if !rejected.is_empty() && rejected != candidate_text => {
                        if rows.as_ref().is_some_and(|r| r.iter().any(|c| c.term == rejected)) {
                            true
                        } else {
                            term_matches_reading(&guard.lexicon, rejected, &effective_pinyin)
                        }
                    }
                    _ => false,
                };
                (trusted, rejected_ok, non_default, rival_ids)
            })
            .unwrap_or((false, false, false, Vec::new()));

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
        let rejected_top_id = rejected_top_text
            .as_deref()
            .filter(|r| !r.is_empty() && *r != candidate_text)
            .map(|r| stable_candidate_id(r, &effective_pinyin));
        // Align with desktop competitive-choice contract (docs/126 / Option 3 A7):
        // record `CNIME|choice|v1|` only on an actual re-selection, a context-free non-default
        // lexicon choice, or where this reading bucket already has competing choice counts —
        // never echo-chamber unconditional default Top-1 accepts (including contextual defaults).
        let choice_competes = rejected_matches_reading
            || is_lexicon_non_default
            || guard
                .data
                .candidate_choice_count(stable_id, with_ctx, bucket, false)
                > 0.0
            || rejected_top_id.is_some_and(|rid| {
                guard
                    .data
                    .candidate_choice_count(rid, with_ctx, bucket, false)
                    > 0.0
            })
            || bucket_rival_ids.iter().any(|&rid| {
                guard
                    .data
                    .candidate_choice_count(rid, with_ctx, bucket, false)
                    > 0.0
            });
        if choice_competes
            && guard
                .data
                .record_candidate_choice(stable_id, with_ctx, bucket, false)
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
            if rejected_matches_reading {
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
        if !guard.data.learning_enabled() {
            return false;
        }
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
        let Some(req_frame) = self.build_remote_next_word_frame(
            input_class,
            context_epoch,
            generation,
            &left_context,
            &prev1,
            &local_candidates,
        )?
        else {
            return Ok(Self::plain_local_fallback(&local_candidates, false));
        };

        let (frame, elapsed_ms, cancel_rx, start_cancel_gen) = match self.send_and_await_datagram(
            &req_frame,
            MessageKind::NextWordResponse,
            generation,
            timeout_ms,
        ) {
            DatagramOutcome::Received {
                frame,
                elapsed_ms,
                cancel_rx,
                start_cancel_gen,
            } => (frame, elapsed_ms, cancel_rx, start_cancel_gen),
            DatagramOutcome::TimedOut => {
                return Ok(Self::plain_local_fallback(&local_candidates, true));
            }
            DatagramOutcome::NotSentOrCancelled => {
                return Ok(Self::plain_local_fallback(&local_candidates, false));
            }
        };
        let Ok(resp) = NextWordResponsePayload::decode(&frame.payload) else {
            return Ok(Self::plain_local_fallback(&local_candidates, false));
        };
        if *cancel_rx.borrow() != start_cancel_gen {
            return Ok(Self::plain_local_fallback(&local_candidates, false));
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
            return Ok(Self::plain_local_fallback(&local_candidates, false));
        }
        scored.sort_by(|a, b| b.0.total_cmp(&a.0));
        let ranked_candidates: Vec<String> = scored.into_iter().map(|(_, t)| t).collect();
        Ok(Self::fuse_with_expected_epoch_gen(
            local_candidates,
            ranked_candidates,
            elapsed_ms,
            context_epoch,
            generation,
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
        let Some(req_bytes) = self.prepare_remote_rank_request(
            input_class,
            context_epoch,
            generation,
            normalized_pinyin,
            left_context,
            local_candidates.clone(),
        )?
        else {
            return Ok(Self::plain_local_fallback(&local_candidates, false));
        };
        let (decoded, elapsed_ms) = match self.execute_remote_rank_frame(
            &req_bytes,
            generation,
            &local_candidates,
            timeout_ms,
        )? {
            Ok(Some(res)) => res,
            Ok(None) => return Ok(Self::plain_local_fallback(&local_candidates, false)),
            Err(()) => return Ok(Self::plain_local_fallback(&local_candidates, true)),
        };
        Ok(Self::fuse_with_expected_epoch_gen(
            local_candidates,
            decoded.ranked_candidates,
            elapsed_ms,
            context_epoch,
            generation,
            decoded.context_epoch,
            decoded.generation,
        ))
    }

    /// Stable variant of [`Self::request_remote_rerank`] that forwards normalized relative
    /// `base_scores` (falling back to `-(rank as f32)` if empty, mismatched, or non-finite),
    /// avoids locking `self.p2p` while waiting, validates the reply strictly against the caller's
    /// `(context_epoch, generation)`, locks `local[0]` when `allow_top1_replace` is `false`,
    /// reorders `#2..` by PC score even when `remote[0] == local[0]`, and — strictly when
    /// `model_id` is a recognized neural tier (`"cnime-host-neural"` / `"cnime-host-neural-v2"`) —
    /// losslessly soft-folds (`is_low_confidence = true`) neural-cliff non-whole / non-personal
    /// fragmented candidates (`syllables >= 3`) while physically exempting 26-key full-coverage
    /// compounds (`is_t9 == false`).
    #[allow(clippy::too_many_arguments)]
    pub fn request_remote_rerank_stable(
        &self,
        input_class: InputFieldClass,
        context_epoch: u64,
        generation: u64,
        normalized_pinyin: String,
        left_context: String,
        local_candidates: Vec<String>,
        base_scores: Vec<f32>,
        allow_top1_replace: bool,
        timeout_ms: u32,
    ) -> Result<FusedCandidateList, FfiError> {
        let Some(prepared) = self.prepare_remote_rank_request_detailed(
            input_class,
            context_epoch,
            generation,
            normalized_pinyin,
            left_context,
            local_candidates.clone(),
            Some(&base_scores),
            allow_top1_replace,
        )?
        else {
            return Ok(Self::plain_local_fallback(&local_candidates, false));
        };
        // Snapshot decode metadata BEFORE awaiting the network response so a concurrent newer
        // decode cannot overwrite the structural metadata belonging to this rerank request.
        let meta_snapshot = self
            .last_decode_meta
            .lock()
            .map(|g| g.clone())
            .unwrap_or_default();
        let (decoded, elapsed_ms) = match self.execute_remote_rank_frame_detailed(
            &prepared.bytes,
            generation,
            &local_candidates,
            timeout_ms,
        )? {
            Ok(Some(res)) => res,
            Ok(None) => return Ok(Self::plain_local_fallback(&local_candidates, false)),
            Err(()) => return Ok(Self::plain_local_fallback(&local_candidates, true)),
        };
        Ok(Self::fuse_remote_detailed_stable(
            &local_candidates,
            &prepared.sent_base_scores,
            prepared.skipped_overlong_candidate,
            &decoded,
            &meta_snapshot,
            elapsed_ms,
            context_epoch,
            generation,
            allow_top1_replace,
        ))
    }

    /// Runs local Lua candidate rules over stage-1 base candidates (works identically offline and in incognito mode).
    pub fn apply_local_rules(
        &self,
        raw_pinyin: String,
        left_context: String,
        base_candidates: Vec<String>,
    ) -> Result<Vec<FfiCandidate>, FfiError> {
        let rows: Vec<CandidateRow> = base_candidates
            .into_iter()
            .map(|text| CandidateRow {
                text,
                pinyin: String::new(),
                consumed: 0,
                is_tail_completion: false,
                score_milli: None,
                syllable_spans: Vec::new(),
            })
            .collect();
        self.apply_rules_keeping_consumed_and_tail(&raw_pinyin, &left_context, &rows, 0)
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
        self.prepare_remote_rank_request_with_scores(
            input_class,
            context_epoch,
            generation,
            normalized_pinyin,
            left_context,
            candidates,
            None,
        )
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
        Self::fuse_with_expected_epoch_gen(
            local_candidates,
            remote_candidates,
            elapsed_ms,
            cur_epoch,
            cur_gen,
            resp_epoch,
            resp_generation,
        )
    }
}

impl MobileImeSession {
    fn sync_user_data_auto_direct_only_with_hook<F: FnOnce()>(
        &self,
        after_export_hook: F,
    ) -> Result<AutoCrdtSyncOutcomeFfi, FfiError> {
        let mode = self.mode.lock().map(|g| *g).unwrap_or(RunMode::LocalOnly);
        if mode == RunMode::LocalOnly {
            return Ok(AutoCrdtSyncOutcomeFfi::SkippedNotDirect);
        }

        // First lock check: short-circuit before exporting/serializing CRDT chunks.
        {
            let mut slot = self
                .p2p
                .lock()
                .map_err(|_| FfiError::Engine("p2p mutex poisoned".to_owned()))?;
            let Some(state) = slot.as_mut() else {
                return Ok(AutoCrdtSyncOutcomeFfi::SkippedNotDirect);
            };
            if state.live_direct_connection().is_none() {
                return Ok(AutoCrdtSyncOutcomeFfi::SkippedNotDirect);
            }
        }

        let chunks_b64 = self.export_local_crdt_chunks_b64()?;
        after_export_hook();

        // Second lock check: guard against switching into LOCAL_ONLY, rerouting to RELAY,
        // or disconnecting during CRDT chunk export.
        let mode_after_export = self.mode.lock().map(|g| *g).unwrap_or(RunMode::LocalOnly);
        if mode_after_export == RunMode::LocalOnly {
            return Ok(AutoCrdtSyncOutcomeFfi::SkippedNotDirect);
        }
        let (remote_changed, incoming) = {
            let mut slot = self
                .p2p
                .lock()
                .map_err(|_| FfiError::Engine("p2p mutex poisoned".to_owned()))?;
            let Some(state) = slot.as_mut() else {
                return Ok(AutoCrdtSyncOutcomeFfi::SkippedNotDirect);
            };
            let Some(conn) = state.live_direct_connection() else {
                return Ok(AutoCrdtSyncOutcomeFfi::SkippedNotDirect);
            };
            let rt = state.rt()?;
            match perform_crdt_sync_bi_stream(rt, &conn, &chunks_b64) {
                Ok(Ok(res)) => res,
                Ok(Err(msg)) => {
                    state.close_active_conn(b"sync-error");
                    return Err(FfiError::Engine(msg));
                }
                Err(()) => {
                    state.close_active_conn(b"sync-timeout");
                    return Err(FfiError::Engine("user data sync timeout".to_owned()));
                }
            }
        };

        let local_changed = self.apply_incoming_crdt_chunks(&incoming)?;
        if local_changed || remote_changed {
            Ok(AutoCrdtSyncOutcomeFfi::SyncedChanged)
        } else {
            Ok(AutoCrdtSyncOutcomeFfi::SyncedUnchanged)
        }
    }

    fn export_local_crdt_chunks_b64(&self) -> Result<Vec<String>, FfiError> {
        let guard = self
            .user_data
            .read()
            .map_err(|_| FfiError::Engine("user_data lock poisoned".to_owned()))?;
        Ok(guard
            .data
            .export_sync_chunks(0, SYNC_EXPORT_CHUNK_BYTES)
            .map_err(|e| FfiError::Engine(format!("export sync chunks: {e}")))?
            .into_iter()
            .map(|c| BASE64_STD.encode(c))
            .collect())
    }

    fn apply_incoming_crdt_chunks(&self, incoming: &[Vec<u8>]) -> Result<bool, FfiError> {
        if incoming.is_empty() {
            return Ok(false);
        }
        let mut guard = self
            .user_data
            .write()
            .map_err(|_| FfiError::Engine("user_data lock poisoned".to_owned()))?;
        let updated = guard
            .data
            .apply_sync_chunks(incoming)
            .map_err(|e| FfiError::Engine(format!("apply sync chunks: {e}")))?;
        if updated {
            guard.dirty_seq = guard.dirty_seq.saturating_add(1);
        }
        Ok(updated)
    }

    fn fuse_with_expected_epoch_gen(
        local_candidates: Vec<String>,
        remote_candidates: Vec<String>,
        elapsed_ms: u32,
        expected_epoch: u64,
        expected_generation: u64,
        resp_epoch: u64,
        resp_generation: u64,
    ) -> FusedCandidateList {
        let outcome = fuse_remote_candidates(
            &local_candidates,
            &remote_candidates,
            elapsed_ms,
            expected_epoch,
            expected_generation,
            resp_epoch,
            resp_generation,
        );
        let locked_first = outcome.tier == FusionTier::CollabLockedFirst;
        let used_remote = outcome.tier != FusionTier::FallbackLocalOnly;
        let timed_out = elapsed_ms > COLLAB_TIER_THRESHOLD_MS;
        let remote_top = remote_candidates.first().cloned();
        FusedCandidateList {
            locked_first,
            used_remote,
            timed_out,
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
                        is_tail_completion: false,
                        score_milli: None,
                        is_low_confidence: false,
                        syllable_spans: Vec::new(),
                    }
                })
                .collect(),
        }
    }

    fn plain_local_fallback(local_candidates: &[String], timed_out: bool) -> FusedCandidateList {
        FusedCandidateList {
            locked_first: false,
            used_remote: false,
            timed_out,
            candidates: local_candidates
                .iter()
                .map(|text| FfiCandidate {
                    text: text.clone(),
                    pinyin: String::new(),
                    annotation: String::new(),
                    tag: String::new(),
                    from_remote: false,
                    consumed_bytes: 0,
                    is_tail_completion: false,
                    score_milli: None,
                    is_low_confidence: false,
                    syllable_spans: Vec::new(),
                })
                .collect(),
        }
    }

    fn send_and_await_datagram(
        &self,
        req_frame: &Frame,
        expected_kind: MessageKind,
        generation: u64,
        timeout_ms: u32,
    ) -> DatagramOutcome {
        let budget_ms = u64::from(timeout_ms.clamp(5, 120));
        let started = Instant::now();
        let waiter_key = (expected_kind as u8, generation);
        let waiter_seq = DATAGRAM_WAITER_SEQ.fetch_add(1, Ordering::Relaxed);
        let (tx, rx) = tokio::sync::oneshot::channel::<Frame>();

        let (conn, rt, waiters, mut rank_cancel_rx, start_cancel_gen) = {
            let Ok(slot) = self.p2p.lock() else {
                return DatagramOutcome::NotSentOrCancelled;
            };
            let Some(state) = slot.as_ref() else {
                return DatagramOutcome::NotSentOrCancelled;
            };
            // Never trigger a cold multi-second reconnect on the interactive typing hot path;
            // reconnects run asynchronously via `wakeup_peer` / `sync_user_data_now`.
            let conn = match state.conn.as_ref() {
                Some(existing) if existing.close_reason().is_none() => existing.clone(),
                _ => return DatagramOutcome::NotSentOrCancelled,
            };
            let Ok(rt) = state.rt_arc() else {
                return DatagramOutcome::NotSentOrCancelled;
            };
            let waiters = Arc::clone(&state.datagram_waiters);
            {
                let Ok(mut map) = waiters.lock() else {
                    return DatagramOutcome::NotSentOrCancelled;
                };
                map.retain(|_, (_, sender)| !sender.is_closed());
                if map.len() >= MAX_DATAGRAM_WAITERS {
                    if let Some(oldest_key) = map.keys().min_by_key(|k| k.1).copied() {
                        map.remove(&oldest_key);
                    }
                }
                map.insert(waiter_key, (waiter_seq, tx));
            }
            let cancel_rx = state.rank_cancel_tx.subscribe();
            let start_gen = *cancel_rx.borrow();
            (conn, rt, waiters, cancel_rx, start_gen)
        };

        let remove_my_waiter = || {
            if let Ok(mut map) = waiters.lock() {
                if map
                    .get(&waiter_key)
                    .is_some_and(|(seq, _)| *seq == waiter_seq)
                {
                    map.remove(&waiter_key);
                }
            }
        };

        if let Err(err) = send_cnip_datagram(&conn, req_frame) {
            remove_my_waiter();
            if matches!(err, TransportError::FrameTooLarge { .. }) {
                return DatagramOutcome::NotSentOrCancelled;
            }
            let mut same_conn = false;
            if let Ok(mut slot) = self.p2p.lock() {
                if let Some(state) = slot.as_mut() {
                    if state
                        .conn
                        .as_ref()
                        .is_some_and(|c| c.stable_id() == conn.stable_id())
                    {
                        same_conn = true;
                        state.consecutive_timeouts = state.consecutive_timeouts.saturating_add(1);
                        state.close_active_conn(b"datagram-send-err");
                    }
                }
            }
            return if same_conn {
                DatagramOutcome::TimedOut
            } else {
                DatagramOutcome::NotSentOrCancelled
            };
        }

        let recv_res = rt.block_on(async {
            tokio::select! {
                _ = wait_cancel_gen(&mut rank_cancel_rx, start_cancel_gen) => Err(DatagramWaitError::Cancelled),
                res = tokio::time::timeout(Duration::from_millis(budget_ms), rx) => match res {
                    Ok(Ok(frame)) => Ok(frame),
                    Ok(Err(_)) => Err(DatagramWaitError::Closed),
                    Err(_) => Err(DatagramWaitError::Timeout),
                }
            }
        });

        match recv_res {
            Ok(frame) => {
                if *rank_cancel_rx.borrow() != start_cancel_gen {
                    return DatagramOutcome::NotSentOrCancelled;
                }
                let elapsed_ms = started.elapsed().as_millis() as u32;
                if let Ok(mut slot) = self.p2p.lock() {
                    if let Some(state) = slot.as_mut() {
                        if state
                            .conn
                            .as_ref()
                            .is_some_and(|c| c.stable_id() == conn.stable_id())
                        {
                            if elapsed_ms > COLLAB_TIER_THRESHOLD_MS {
                                state.consecutive_timeouts =
                                    state.consecutive_timeouts.saturating_add(1);
                            } else {
                                state.consecutive_timeouts = 0;
                            }
                            if let Some(info) = state.active_peer.as_mut() {
                                info.rtt_ms = elapsed_ms;
                            }
                        }
                    }
                }
                DatagramOutcome::Received {
                    frame,
                    elapsed_ms,
                    cancel_rx: rank_cancel_rx,
                    start_cancel_gen,
                }
            }
            Err(wait_err) => {
                remove_my_waiter();
                match wait_err {
                    DatagramWaitError::Cancelled => DatagramOutcome::NotSentOrCancelled,
                    DatagramWaitError::Closed => {
                        let mut same_conn = false;
                        if let Ok(mut slot) = self.p2p.lock() {
                            if let Some(state) = slot.as_mut() {
                                if state
                                    .conn
                                    .as_ref()
                                    .is_some_and(|c| c.stable_id() == conn.stable_id())
                                {
                                    same_conn = true;
                                    state.consecutive_timeouts =
                                        state.consecutive_timeouts.saturating_add(1);
                                    state.close_active_conn(b"datagram-rx-closed");
                                }
                            }
                        }
                        if same_conn {
                            DatagramOutcome::TimedOut
                        } else {
                            DatagramOutcome::NotSentOrCancelled
                        }
                    }
                    DatagramWaitError::Timeout => {
                        if let Ok(mut slot) = self.p2p.lock() {
                            if let Some(state) = slot.as_mut() {
                                if state
                                    .conn
                                    .as_ref()
                                    .is_some_and(|c| c.stable_id() == conn.stable_id())
                                {
                                    state.consecutive_timeouts =
                                        state.consecutive_timeouts.saturating_add(1);
                                }
                            }
                        }
                        DatagramOutcome::TimedOut
                    }
                }
            }
        }
    }

    fn execute_remote_rank_frame(
        &self,
        req_bytes: &[u8],
        generation: u64,
        local_candidates: &[String],
        timeout_ms: u32,
    ) -> Result<Result<Option<(DecodedRankResponse, u32)>, ()>, FfiError> {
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
        let (frame, elapsed_ms, cancel_rx, start_cancel_gen) = match self.send_and_await_datagram(
            &req_frame,
            MessageKind::RankResponse,
            generation,
            timeout_ms,
        ) {
            DatagramOutcome::Received {
                frame,
                elapsed_ms,
                cancel_rx,
                start_cancel_gen,
            } => (frame, elapsed_ms, cancel_rx, start_cancel_gen),
            DatagramOutcome::TimedOut => return Ok(Err(())),
            DatagramOutcome::NotSentOrCancelled => return Ok(Ok(None)),
        };
        let Ok(resp_bytes) = frame.encode() else {
            return Ok(Ok(None));
        };
        let Ok(decoded) =
            self.decode_remote_rank_response(resp_bytes, local_candidates.to_vec())
        else {
            return Ok(Ok(None));
        };
        if *cancel_rx.borrow() != start_cancel_gen {
            return Ok(Ok(None));
        }
        Ok(Ok(Some((decoded, elapsed_ms))))
    }

    fn decode_remote_rank_response_detailed(
        frame_bytes: &[u8],
        request_candidates: &[String],
    ) -> Result<DetailedRankResponse, FfiError> {
        if frame_bytes.len() < HEADER_BYTES {
            return Err(FfiError::Engine(
                "truncated CNIP RankResponse frame".to_owned(),
            ));
        }
        let header = FrameHeader::decode(&frame_bytes[..HEADER_BYTES])
            .map_err(|e| FfiError::Engine(e.to_string()))?;
        if header.kind != MessageKind::RankResponse {
            return Err(FfiError::Engine("unexpected CNIP message kind".to_owned()));
        }
        let payload = &frame_bytes[HEADER_BYTES..];
        if usize::try_from(header.payload_len).ok() != Some(payload.len()) {
            return Err(FfiError::Engine(
                "CNIP RankResponse length mismatch".to_owned(),
            ));
        }
        let resp =
            RankResponsePayload::decode(payload).map_err(|e| FfiError::Engine(e.to_string()))?;
        let mut scored: Vec<(usize, String, f32)> = resp
            .scores
            .iter()
            .filter_map(|item| {
                let idx = usize::try_from(item.stable_id.checked_sub(1)?).ok()?;
                let text = request_candidates.get(idx)?.clone();
                Some((idx, text, item.score))
            })
            .collect();
        scored.sort_by(|a, b| b.2.total_cmp(&a.2).then_with(|| a.0.cmp(&b.0)));
        Ok(DetailedRankResponse {
            context_epoch: resp.context_epoch,
            generation: resp.pool_revision,
            model_id: resp.model_id,
            model_version: resp.model_version,
            scored_candidates: scored,
        })
    }

    fn execute_remote_rank_frame_detailed(
        &self,
        req_bytes: &[u8],
        generation: u64,
        local_candidates: &[String],
        timeout_ms: u32,
    ) -> Result<Result<Option<(DetailedRankResponse, u32)>, ()>, FfiError> {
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
        let (frame, elapsed_ms, cancel_rx, start_cancel_gen) = match self.send_and_await_datagram(
            &req_frame,
            MessageKind::RankResponse,
            generation,
            timeout_ms,
        ) {
            DatagramOutcome::Received {
                frame,
                elapsed_ms,
                cancel_rx,
                start_cancel_gen,
            } => (frame, elapsed_ms, cancel_rx, start_cancel_gen),
            DatagramOutcome::TimedOut => return Ok(Err(())),
            DatagramOutcome::NotSentOrCancelled => return Ok(Ok(None)),
        };
        let Ok(resp_bytes) = frame.encode() else {
            return Ok(Ok(None));
        };
        let Ok(decoded) =
            Self::decode_remote_rank_response_detailed(&resp_bytes, local_candidates)
        else {
            return Ok(Ok(None));
        };
        if *cancel_rx.borrow() != start_cancel_gen {
            return Ok(Ok(None));
        }
        Ok(Ok(Some((decoded, elapsed_ms))))
    }

    #[allow(clippy::too_many_arguments)]
    fn fuse_remote_detailed_stable(
        local_candidates: &[String],
        sent_base_scores: &HashMap<usize, f32>,
        skipped_overlong_candidate: bool,
        decoded: &DetailedRankResponse,
        meta_snapshot: &HashMap<String, CandidateStructMeta>,
        elapsed_ms: u32,
        expected_epoch: u64,
        expected_generation: u64,
        allow_top1_replace: bool,
    ) -> FusedCandidateList {
        let timed_out = elapsed_ms > COLLAB_TIER_THRESHOLD_MS;
        if decoded.context_epoch != expected_epoch
            || decoded.generation != expected_generation
            || decoded.scored_candidates.is_empty()
            || timed_out
        {
            return Self::plain_local_fallback(local_candidates, timed_out);
        }

        let neural_weight =
            neural_rank_weight_for_model(&decoded.model_id, &decoded.model_version);
        let mut pure_nl = HashMap::<usize, f32>::new();
        let mut best_nl_by_len = HashMap::<usize, f32>::new();
        let mut count_by_len = HashMap::<usize, usize>::new();
        let mut best_per_char_nl = f32::NEG_INFINITY;
        if let Some(weight) = neural_weight {
            for &(orig_idx, ref text, remote_score) in &decoded.scored_candidates {
                if let Some(&sent_base) = sent_base_scores.get(&orig_idx) {
                    if remote_score.is_finite() && sent_base.is_finite() {
                        let nl = (remote_score - sent_base) / weight;
                        if nl.is_finite() {
                            let char_len = text.chars().count().max(1);
                            pure_nl.insert(orig_idx, nl);
                            best_nl_by_len
                                .entry(char_len)
                                .and_modify(|v| *v = v.max(nl))
                                .or_insert(nl);
                            *count_by_len.entry(char_len).or_insert(0) += 1;
                            let per_char = nl / (char_len as f32);
                            if per_char > best_per_char_nl {
                                best_per_char_nl = per_char;
                            }
                        }
                    }
                }
            }
        }
        let can_cliff_fold = neural_weight.is_some() && best_per_char_nl.is_finite();
        let remote_top = decoded
            .scored_candidates
            .first()
            .map(|(_, text, _)| text.clone());
        let local_top = local_candidates.first().map(String::as_str);
        let fast_replace = allow_top1_replace && elapsed_ms <= FAST_TIER_THRESHOLD_MS;
        let locked_first = !fast_replace;
        let dominant_syllables = local_candidates
            .first()
            .and_then(|t| meta_snapshot.get(t))
            .map_or(0, |m| m.syllables);

        let should_soft_fold_cliff = |orig_idx: usize, text: &str| -> bool {
            if !can_cliff_fold
                || (locked_first && local_top == Some(text))
                || remote_top.as_deref() == Some(text)
            {
                return false;
            }
            // Fail-closed: only soft-fold candidates confirmed by local structural metadata to be
            // non-whole, non-personal fragments with `syllables >= 3`.
            let Some(meta) = meta_snapshot.get(text) else {
                return false;
            };
            if meta.is_whole || meta.is_personal || meta.syllables < 3 {
                return false;
            }
            // Physical 26-key isolation: 26-key full-coverage compounds are 100% exempt.
            if !meta.is_t9 && meta.is_full_coverage {
                return false;
            }
            let Some(&nl) = pure_nl.get(&orig_idx) else {
                return false;
            };
            let char_len = text.chars().count().max(1);
            // BOS-safe cross-length scaling: lone 3-char scaling is allowed ONLY for shorter
            // T9 non-full-coverage異切 fragments (`meta.syllables < dominant_syllables`), never
            // in genuine 3-syllable pools. Skipped overlong peers also disable cross-length scaling.
            let allow_lone_cross_len = !skipped_overlong_candidate
                && (char_len >= 4
                    || (meta.is_t9
                        && char_len == 3
                        && meta.syllables < dominant_syllables
                        && !meta.is_full_coverage));
            let drop = if count_by_len.get(&char_len).copied().unwrap_or(0) >= 2 {
                best_nl_by_len
                    .get(&char_len)
                    .map_or(0.0, |&best_same| best_same - nl)
            } else if allow_lone_cross_len {
                best_per_char_nl * (char_len as f32) - nl
            } else {
                0.0
            };
            let threshold = if meta.is_t9 && meta.is_full_coverage {
                REMOTE_T9_FULL_COV_CLIFF_DROP_NATS
            } else {
                REMOTE_NEURAL_CLIFF_DROP_NATS
            };
            drop >= threshold
        };

        let mut ordered = Vec::<(String, bool)>::with_capacity(local_candidates.len());
        let mut soft_folded = Vec::<String>::new();
        let mut seen = HashSet::<String>::with_capacity(local_candidates.len());

        if locked_first {
            if let Some(first) = local_candidates.first() {
                ordered.push((first.clone(), false));
                seen.insert(first.clone());
            }
        }
        for &(orig_idx, ref text, _) in &decoded.scored_candidates {
            if seen.contains(text) {
                continue;
            }
            if should_soft_fold_cliff(orig_idx, text) {
                seen.insert(text.clone());
                soft_folded.push(text.clone());
                continue;
            }
            if seen.insert(text.clone()) {
                ordered.push((text.clone(), false));
            }
        }
        // Preserve any unscored local tail candidates ahead of soft-folded low-confidence items.
        for text in local_candidates {
            if seen.insert(text.clone()) {
                ordered.push((text.clone(), false));
            }
        }
        // Append soft-folded low-confidence candidates losslessly at the tail (`is_low_confidence = true`).
        for text in soft_folded {
            ordered.push((text, true));
        }

        let suppress_top1_badge = !allow_top1_replace && remote_top.as_deref() == local_top;
        FusedCandidateList {
            locked_first,
            used_remote: true,
            timed_out: false,
            candidates: ordered
                .into_iter()
                .enumerate()
                .map(|(idx, (text, is_low_confidence))| {
                    let is_remote_hit = !is_low_confidence
                        && remote_top.as_deref() == Some(text.as_str())
                        && !(suppress_top1_badge && idx == 0);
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
                        is_tail_completion: false,
                        score_milli: None,
                        is_low_confidence,
                        syllable_spans: Vec::new(),
                    }
                })
                .collect(),
        }
    }

    fn effective_peer_max_rank_candidate_chars(&self) -> usize {
        let local_cap = MAX_RANK_CANDIDATE_CHARS.max(LEGACY_PEER_MAX_RANK_CANDIDATE_CHARS);
        if let Ok(slot) = self.p2p.lock() {
            if let Some(state) = slot.as_ref() {
                if let Some(peer_cap) = state.peer_max_rank_candidate_chars {
                    return peer_cap.clamp(LEGACY_PEER_MAX_RANK_CANDIDATE_CHARS, local_cap);
                }
            }
        }
        local_cap
    }

    #[allow(clippy::too_many_arguments)]
    fn prepare_remote_rank_request_with_scores(
        &self,
        input_class: InputFieldClass,
        context_epoch: u64,
        generation: u64,
        normalized_pinyin: String,
        left_context: String,
        candidates: Vec<String>,
        base_scores: Option<&[f32]>,
    ) -> Result<Option<Vec<u8>>, FfiError> {
        Ok(self
            .prepare_remote_rank_request_detailed(
                input_class,
                context_epoch,
                generation,
                normalized_pinyin,
                left_context,
                candidates,
                base_scores,
                true,
            )?
            .map(|prepared| prepared.bytes))
    }

    #[allow(clippy::too_many_arguments)]
    fn prepare_remote_rank_request_detailed(
        &self,
        input_class: InputFieldClass,
        context_epoch: u64,
        generation: u64,
        normalized_pinyin: String,
        left_context: String,
        candidates: Vec<String>,
        base_scores: Option<&[f32]>,
        allow_top1_replace: bool,
    ) -> Result<Option<PreparedRemoteRankRequest>, FfiError> {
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

        let effective_max_chars = self.effective_peer_max_rank_candidate_chars();
        // Guardrail (`SA-185-01`): if local #1 exceeds peer's negotiated char cap, short-circuit
        // locally (`Ok(None)`, `timed_out = false`) rather than dropping #1 and letting shorter
        // mis-segmented noise outrank it or triggering legacy-PC silent-drop timeouts.
        if let Some(lead) = candidates.first() {
            let lead_chars = ime_script_convert::model_context(lead).chars().count();
            if lead_chars == 0 || lead_chars > effective_max_chars {
                return Ok(None);
            }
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
        let valid_scores = base_scores
            .filter(|scores| scores.len() == candidates.len() && !scores.is_empty())
            .filter(|scores| scores.iter().all(|s| s.is_finite()));
        // When `local[0]` is locked (`!allow_top1_replace`) and carries an outlier personal-term
        // score far above `#2..` (`scores[0] - tail_max > 8.0`), normalizing against `scores[0]`
        // would flat-clamp every `#2..` candidate to `-8.0` and erase their relative local margins.
        // Anchor `#2..` on `tail_max` in that case while keeping `[0]` clamped at `0.0`.
        let score_anchor = valid_scores.and_then(|scores| {
            let global_max = scores.iter().copied().reduce(f32::max)?;
            if !allow_top1_replace && scores.len() >= 2 {
                if let Some(tail_max) = scores[1..].iter().copied().reduce(f32::max) {
                    if scores[0] - tail_max > 8.0 {
                        return Some(tail_max);
                    }
                }
            }
            Some(global_max)
        });
        let mut seen_texts = std::collections::HashSet::new();
        let mut rank_cands = Vec::new();
        let mut skipped_overlong_candidate = false;
        for (orig_idx, text) in candidates.into_iter().enumerate() {
            if rank_cands.len() >= MAX_RANK_CANDIDATES {
                break;
            }
            let model_text = ime_script_convert::model_context(&text);
            let chars = model_text.chars().count();
            if chars > effective_max_chars {
                skipped_overlong_candidate = true;
                continue;
            }
            if chars == 0 || !seen_texts.insert(model_text.clone()) {
                continue;
            }
            let rank = rank_cands.len();
            let base_score = match (valid_scores, score_anchor) {
                (Some(scores), Some(anchor)) => (scores[orig_idx] - anchor).clamp(-8.0, 0.0),
                _ => -(rank as f32),
            };
            rank_cands.push(RankCandidatePayload {
                // Bind `stable_id` to the ORIGINAL `candidates` index + 1 so
                // `decode_remote_rank_response` maps every score back to the exact candidate
                // even when long/duplicate items were skipped or converted for Simplified scoring.
                stable_id: (orig_idx as u64) + 1,
                text: model_text,
                base_score,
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
                let sent_base_scores: HashMap<usize, f32> = rank_cands
                    .iter()
                    .filter_map(|c| {
                        let orig_idx = usize::try_from(c.stable_id.checked_sub(1)?).ok()?;
                        Some((orig_idx, c.base_score))
                    })
                    .collect();
                return Ok(Some(PreparedRemoteRankRequest {
                    bytes,
                    sent_base_scores,
                    skipped_overlong_candidate,
                }));
            }
            if rank_cands.len() <= 2 {
                return Ok(None);
            }
            rank_cands.pop();
        }
    }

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

    /// Runs the Lua candidate hook and carries each base row's pinyin, consumed byte count,
    /// tail-completion flag, and local score through it. Rows the hook adds (a date for `rq`, say)
    /// convert `whole` bytes with `is_tail_completion = false` and `score_milli = None`.
    fn apply_rules_keeping_consumed_and_tail(
        &self,
        raw_pinyin: &str,
        left_context: &str,
        rows: &[CandidateRow],
        whole: usize,
    ) -> Result<Vec<FfiCandidate>, FfiError> {
        let lua_guard = self
            .lua
            .lock()
            .map_err(|_| FfiError::Engine("lua mutex poisoned".to_owned()))?;
        let ctx = LuaInputContext::now(raw_pinyin.to_owned(), left_context.to_owned());
        let input: Vec<LuaCandidate> = rows
            .iter()
            .map(|row| LuaCandidate {
                text: row.text.clone(),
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
                let (pinyin, consumed, is_tail_completion, score_milli, syllable_spans) = rows
                    .iter()
                    .find(|row| row.text == c.text)
                    .map_or((String::new(), whole, false, None, Vec::new()), |row| {
                        (
                            row.pinyin.clone(),
                            row.consumed,
                            row.is_tail_completion,
                            row.score_milli,
                            row.syllable_spans.clone(),
                        )
                    });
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
                    is_tail_completion,
                    score_milli,
                    is_low_confidence: false,
                    syllable_spans,
                }
            })
            .collect())
    }
}

fn clean_t9_locked_syllables(locked_syllables: Vec<String>) -> Vec<String> {
    locked_syllables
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
        .collect()
}

fn clean_t9_digits_input(digits: &str) -> String {
    let mut clean_digits = String::with_capacity(digits.len());
    let mut prev_sep = false;
    for b in digits.bytes() {
        match b {
            b'2'..=b'9' => {
                clean_digits.push(char::from(b));
                prev_sep = false;
            }
            b'\'' | b'1' if !prev_sep => {
                clean_digits.push('\'');
                prev_sep = true;
            }
            _ => {}
        }
    }
    clean_digits
}

fn normalize_t9_constraints(
    constraints: &[T9SlotConstraint],
    pure_digit_len: usize,
) -> Vec<CoreT9SlotConstraint> {
    constraints
        .iter()
        .filter_map(|c| {
            let start = usize::try_from(c.start_digit).ok()?;
            let end = usize::try_from(c.end_digit).ok()?;
            let clean = c.syllable.trim().to_ascii_lowercase();
            if start < end
                && end <= pure_digit_len
                && !clean.is_empty()
                && clean.bytes().all(|b| b.is_ascii_lowercase())
            {
                Some(CoreT9SlotConstraint {
                    start_digit: start,
                    end_digit: end,
                    syllable: clean,
                })
            } else {
                None
            }
        })
        .collect()
}

fn reading_syllable_spans(
    pinyin: &str,
    locked_count: usize,
    expected_pure_digits: usize,
    path_digit_ends: &BTreeMap<String, Vec<usize>>,
    path_penalties: &BTreeMap<String, f32>,
    path_is_tail: &BTreeMap<String, bool>,
) -> Vec<T9SyllableSpan> {
    if pinyin.is_empty() {
        return Vec::new();
    }
    let syls: Vec<&str> = pinyin.split_ascii_whitespace().collect();
    if syls.is_empty() {
        return Vec::new();
    }
    if syls.len() <= locked_count {
        return syls
            .into_iter()
            .map(|syl| T9SyllableSpan {
                start_digit: 0,
                end_digit: 0,
                syllable: syl.to_owned(),
            })
            .collect();
    }
    let exact_ends = path_digit_ends
        .get(pinyin)
        .filter(|ends| ends.len() == syls.len() && ends[syls.len() - 1] == expected_pure_digits)
        .or_else(|| {
            let prefix_needle = format!("{pinyin} ");
            path_digit_ends
                .iter()
                .filter(|(k, ends)| {
                    k.starts_with(&prefix_needle)
                        && ends.len() >= syls.len()
                        && ends[syls.len() - 1] == expected_pure_digits
                })
                .min_by(|(ka, _), (kb, _)| {
                    let tail_a = path_is_tail.get(*ka).copied().unwrap_or(false);
                    let tail_b = path_is_tail.get(*kb).copied().unwrap_or(false);
                    let pen_a = path_penalties.get(*ka).copied().unwrap_or(0.0);
                    let pen_b = path_penalties.get(*kb).copied().unwrap_or(0.0);
                    tail_a
                        .cmp(&tail_b)
                        .then_with(|| (pen_a > 0.01).cmp(&(pen_b > 0.01)))
                        .then_with(|| pen_a.total_cmp(&pen_b))
                        .then_with(|| ka.cmp(kb))
                })
                .map(|(_, ends)| ends)
        });
    if let Some(ends) = exact_ends {
        let mut out = Vec::with_capacity(syls.len());
        for (k, &syl) in syls.iter().enumerate() {
            if k < locked_count {
                out.push(T9SyllableSpan {
                    start_digit: 0,
                    end_digit: 0,
                    syllable: syl.to_owned(),
                });
            } else {
                let prev = if k == locked_count { 0 } else { ends[k - 1] };
                let end = ends[k];
                out.push(T9SyllableSpan {
                    start_digit: u32::try_from(prev).unwrap_or(u32::MAX),
                    end_digit: u32::try_from(end).unwrap_or(u32::MAX),
                    syllable: syl.to_owned(),
                });
            }
        }
        return out;
    }

    let unlocked = &syls[locked_count..];
    let total_letters: usize = unlocked
        .iter()
        .map(|syl| {
            syl.chars()
                .filter(|&ch| ime_pinyin::letter_to_t9_digit(ch).is_some())
                .count()
        })
        .sum();
    let mut out = Vec::with_capacity(syls.len());
    if total_letters != expected_pure_digits && unlocked.len() == expected_pure_digits {
        // 1-digit-per-syllable jianpin alignment (consistent with `user_reading_satisfies_constraints`),
        // avoiding truncated empty spans such as `[4, 4)` for 4-digit jianpin user terms.
        for (k, &syl) in syls.iter().enumerate() {
            if k < locked_count {
                out.push(T9SyllableSpan {
                    start_digit: 0,
                    end_digit: 0,
                    syllable: syl.to_owned(),
                });
            } else {
                let idx = k - locked_count;
                out.push(T9SyllableSpan {
                    start_digit: u32::try_from(idx).unwrap_or(u32::MAX),
                    end_digit: u32::try_from(idx + 1).unwrap_or(u32::MAX),
                    syllable: syl.to_owned(),
                });
            }
        }
        return out;
    }

    let mut cursor = 0_usize;
    for (k, &syl) in syls.iter().enumerate() {
        if k < locked_count {
            out.push(T9SyllableSpan {
                start_digit: 0,
                end_digit: 0,
                syllable: syl.to_owned(),
            });
        } else {
            let len = syl
                .chars()
                .filter(|&ch| ime_pinyin::letter_to_t9_digit(ch).is_some())
                .count();
            let start = cursor;
            let end = (cursor + len).min(expected_pure_digits.max(cursor));
            cursor = end;
            out.push(T9SyllableSpan {
                start_digit: u32::try_from(start).unwrap_or(u32::MAX),
                end_digit: u32::try_from(end).unwrap_or(u32::MAX),
                syllable: syl.to_owned(),
            });
        }
    }
    out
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
        if fused.locked_first {
            assert_eq!(fused.candidates[0].text, cands[0]);
            assert_eq!(fused.candidates[1].text, last_cand);
            assert!(fused.candidates[1].from_remote);
        } else {
            assert_eq!(fused.candidates[0].text, last_cand);
            assert!(fused.candidates[0].from_remote);
        }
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
                                max_rank_candidate_chars: Some(MAX_RANK_CANDIDATE_CHARS as u8),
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

        // Verify prepare_remote_rank_request short-circuits when lead #1 exceeds effective char cap
        // (SA-185-01), and preserves original indices when skipping a non-lead >12-char item while
        // tail-truncating >64-char left_context without overflowing datagram cap.
        let long_ctx = "中".repeat(120);
        let overlong_lead = vec![
            "这是一个超过十二个字的长候选词".to_owned(),
            "你好".to_owned(),
            "泥嚎".to_owned(),
        ];
        assert!(
            session
                .prepare_remote_rank_request(
                    InputFieldClass::Normal,
                    1,
                    2,
                    "ni hao".to_owned(),
                    long_ctx.clone(),
                    overlong_lead,
                )
                .expect("prepare overlong lead")
                .is_none(),
            "overlong lead #1 must short-circuit locally rather than sending truncated tail"
        );
        let mixed_cands = vec![
            "你好".to_owned(),
            "这是一个超过十二个字的长候选词".to_owned(),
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
        assert_eq!(decoded_req.candidates[0].stable_id, 1); // index 0 + 1 ("你好")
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
                                        max_rank_candidate_chars: Some(MAX_RANK_CANDIDATE_CHARS as u8),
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
        let mut blob = DeviceCredentialsBlob::new_unlinked([0x99; 16], &mobile_id);
        blob.trusted_peers = vec![
            make_trusted(&laptop_id, 0x11, "Battery-Laptop"),
            make_trusted(&desktop_id, 0x22, "AC-Desktop"),
            make_trusted(&slow_wan_id, 0x33, "Slow-WAN"),
        ];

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
                                        max_rank_candidate_chars: Some(MAX_RANK_CANDIDATE_CHARS as u8),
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
        let mut blob = DeviceCredentialsBlob::new_unlinked([0x55; 16], &mobile_id);
        blob.trusted_peers = vec![TrustedPeer {
            device_id: [0x66; 16],
            device_name: "NextWord-PC".to_owned(),
            platform: PlatformKind::Windows,
            can_serve_compute: true,
            mldsa87_pubkey: pc_id.public_key_bytes().to_vec(),
            pubkey_sha384: pc_id.fingerprint_sha384().to_vec(),
            mdns_secret: None,
            hub_only: false,
        }];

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
                                    max_rank_candidate_chars: Some(MAX_RANK_CANDIDATE_CHARS as u8),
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
        let mut blob = DeviceCredentialsBlob::new_unlinked([0x77; 16], &mobile_id);
        blob.trusted_peers = vec![TrustedPeer {
            device_id: [0x88; 16],
            device_name: "Win11-Workstation".to_owned(),
            platform: PlatformKind::Windows,
            can_serve_compute: true,
            mldsa87_pubkey: pc_id.public_key_bytes().to_vec(),
            pubkey_sha384: pc_id.fingerprint_sha384().to_vec(),
            mdns_secret: None,
            hub_only: false,
        }];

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

    fn test_make_passport(tag: &str, exp_unix: i64) -> String {
        let payload = format!(
            r#"{{"v":1,"kid":"rk-1","uid":"{}","did":"{}","srv":false,"ep":1,"gen":1,"iat":{},"exp":{}}}"#,
            format_uuid(&[0x09; 16]),
            format_uuid(&[0x01; 16]),
            exp_unix.saturating_sub(86_400),
            exp_unix
        );
        let mut sig = [0x3B_u8; 64];
        for (i, b) in tag.as_bytes().iter().take(16).enumerate() {
            sig[i] ^= *b;
        }
        format!(
            "v1.rk-1.{}.{}",
            ime_p2p_quic::encode_b64url(payload.as_bytes()),
            ime_p2p_quic::encode_b64url(&sig)
        )
    }

    fn test_make_signed_relay_map(
        sk: &ime_p2p_quic::ClientSigningKey,
        node_id: &str,
        http_base_url: &str,
        map_seq: i64,
    ) -> (VerifiedRelayMap, SignedEnvelope) {
        let ws_base = http_base_url.replacen("http://", "ws://", 1);
        let wire = ime_p2p_quic::RelayMapWire {
            v: 1,
            map_seq,
            generated_at: now_unix_secs(),
            nodes: vec![ime_p2p_quic::RelayMapNode {
                id: node_id.to_owned(),
                region: "test-local".to_owned(),
                signal_base_url: http_base_url.to_owned(),
                relay_ws_base_url: ws_base,
                stun_addrs: Vec::new(),
                priority: 100,
            }],
        };
        let env = ime_p2p_quic::sign_envelope(ime_p2p_quic::DOMAIN_RELAY_MAP, &wire, &[sk]).unwrap();
        let ks = ClientKeySet::new(vec![sk.public_key()]).unwrap();
        let verified = ime_p2p_quic::verify_relay_map(&env, &ks, true).unwrap();
        (verified, env)
    }

    fn test_seed_cloud_state(
        st: &mut MobileP2pState,
        sk: &ime_p2p_quic::ClientSigningKey,
        node_url: &str,
        passport: &str,
    ) {
        let ks = Arc::new(ClientKeySet::new(vec![sk.public_key()]).unwrap());
        let (rm, env) = test_make_signed_relay_map(sk, "jp-test-1", node_url, 1);
        st.client_keys = ks;
        st.relay_map = Some(rm);
        st.relay_map_envelope = Some(env);
        st.relay_map_seq = 1;
        st.passport = Some(Zeroizing::new(passport.to_owned()));
        st.passport_expires_at_unix = now_unix_secs() + 86_400 * 10;
        st.passport_refreshed_at_unix = now_unix_secs();
        st.user_id = Some([0x09; 16]);
        st.user_epoch = 1;
        st.dir_seq = 1;
    }

    #[test]
    fn mobile_revocation_hub_eviction_and_active_conn_cutoff() {
        let sk = ime_p2p_quic::ClientSigningKey::generate("ck-rev").unwrap();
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
        let updated_json =
            remove_trusted_peer(blob.to_json_bytes().unwrap(), encode_hex(&rev_uuid)).unwrap();
        let updated = DeviceCredentialsBlob::from_json_bytes(&updated_json).unwrap();
        assert!(updated.is_peer_revoked(&rev_uuid, &[0; SHA384_BYTES]));
        assert!(updated.is_peer_revoked(&[0; 16], &rev_pc.fingerprint_sha384()));

        // Cloud `/peers` returning unknown or revoked device IDs must NEVER inject untrusted keys!
        let rev_ids: HashSet<[u8; 16]> = updated.revoked_peer_ids.iter().copied().collect();
        let rev_shas: HashSet<[u8; SHA384_BYTES]> = updated
            .revoked_pubkey_sha384
            .iter()
            .filter_map(|v| <[u8; SHA384_BYTES]>::try_from(v.as_slice()).ok())
            .collect();
        let local_meta = vec![(qr_pc.fingerprint_sha384(), qr_uuid, "QR-PC".to_owned())];
        let unknown_online = CloudOnlinePeer {
            device_id: [0x44; 16],
            lan_addrs: vec!["192.168.1.44:41890".to_owned()],
            ipv6_addrs: Vec::new(),
            stun_ipv4: None,
            nat_type: NatType::Cone,
            infer_benchmark_ms: 4,
            on_ac_power: true,
            relay_id: "jp-test-1".to_owned(),
            signal_ready: true,
            updated_at: "2026-12-28T00:00:00Z".to_owned(),
        };
        let revoked_online = CloudOnlinePeer {
            device_id: rev_uuid,
            ..unknown_online.clone()
        };
        let merged = merge_cloud_online_with_verified_peers(
            [0x01; 16],
            &[(
                "jp-test-1".to_owned(),
                "http://127.0.0.1:9999".to_owned(),
                100,
                vec![unknown_online, revoked_online],
            )],
            &[],
            &local_meta,
            &rev_ids,
            &rev_shas,
        );
        assert!(merged.is_empty());

        // Stale primary_lan + extra_lan must NOT starve online cloud peers.
        let stale_p = "10.0.0.1:41890".parse().unwrap();
        let stale_e = vec![
            "10.0.0.2:41890".parse().unwrap(),
            "10.0.0.3:41890".parse().unwrap(),
        ];
        let online1 = make_relay_test_entry(
            [0x51; 16],
            "Hub1",
            true,
            true,
            vec!["192.168.1.10:41890".to_owned()],
            Vec::new(),
            None,
            NatType::Cone,
            "http://127.0.0.1:9999",
        );
        let online2 = make_relay_test_entry(
            [0x52; 16],
            "Hub2",
            true,
            true,
            vec!["192.168.1.20:41890".to_owned()],
            Vec::new(),
            None,
            NatType::Cone,
            "http://127.0.0.1:9999",
        );
        let targets = build_dial_targets(
            Some(stale_p),
            &stale_e,
            &[],
            &HashMap::new(),
            Some(&[online1, online2]),
            true,
        );
        assert_eq!(targets.len(), 3);
        assert!(targets.iter().any(|t| t.device_id == Some([0x51; 16])));
        assert!(targets.iter().any(|t| t.device_id == Some([0x52; 16])));

        // Live `refresh_passport_from_imehub` returning signed `PeerDirectory` that omits `hub_pc`
        // must immediately evict `hub_pc` and close its active QUIC connection with `peer-revoked`!
        use std::net::TcpListener;
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let hub_url = format!("http://{}", listener.local_addr().unwrap());
        let (_rm, rm_env) = test_make_signed_relay_map(&sk, "jp-test-1", &hub_url, 1);
        let next_passport = test_make_passport("fresh-p2", now_unix_secs() + 86_400 * 10);
        let dir_wire = ime_p2p_quic::PeerDirectoryWire {
            v: 1,
            uid: format_uuid(&[0x09; 16]),
            user_epoch: 1,
            dir_seq: 2,
            lan_discovery_key_b64: ime_p2p_quic::encode_b64url(&[0x44; 32]),
            issued_at: now_unix_secs(),
            devices: vec![ime_p2p_quic::PeerDirectoryDeviceWire {
                device_id: format_uuid(&[0x01; 16]),
                device_name: "Phone".to_owned(),
                platform: "android".to_owned(),
                can_serve_compute: false,
                mldsa87_pubkey_b64: BASE64_STD.encode(mob_id.public_key_bytes()),
                pubkey_sha384_hex: encode_hex(&mob_id.fingerprint_sha384()),
                passport_gen: 1,
            }],
        };
        let dir_env =
            ime_p2p_quic::sign_envelope(ime_p2p_quic::DOMAIN_PEER_DIRECTORY, &dir_wire, &[&sk])
                .unwrap();
        let refresh_body = serde_json::json!({
            "passport": next_passport,
            "passport_expires_at": "2027-01-10T00:00:00Z",
            "peer_directory": dir_env,
            "relay_map": rm_env,
        })
        .to_string();
        let hub_srv = std::thread::spawn(move || {
            for _ in 0..2 {
                if let Ok((mut stream, _)) = listener.accept() {
                    let req = read_mock_http_request(&mut stream);
                    if req.contains("/api/v1/ime/passport/refresh") {
                        write_mock_http_response(&mut stream, "200 OK", &refresh_body);
                    } else {
                        write_mock_http_response(
                            &mut stream,
                            "200 OK",
                            r#"{"self_device_id":"01010101-0101-0101-0101-010101010101","node_id":"jp-test-1","peers":[]}"#,
                        );
                    }
                }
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
        cfg_blob.hub_base_url = hub_url.clone();
        cfg_blob.device_token = Some([0x55; DEVICE_TOKEN_BYTES]);
        let session = MobileImeSession::new(RunMode::SmartCollaborative).unwrap();
        session
            .configure_p2p_peer(cfg_blob.to_json_bytes().unwrap(), srv_addr.to_string())
            .unwrap();
        let p1 = test_make_passport("p1", now_unix_secs() + 86_400 * 10);
        let conn = {
            let mut slot = session.p2p.lock().unwrap();
            let st = slot.as_mut().unwrap();
            test_seed_cloud_state(st, &sk, &hub_url, &p1);
            let cached_entry = make_relay_test_entry(
                hub_uuid,
                "Hub-PC",
                true,
                true,
                vec![srv_addr.to_string()],
                Vec::new(),
                None,
                NatType::Cone,
                &hub_url,
            );
            st.cached_cloud_peers = Some((Instant::now(), vec![cached_entry]));
            st.elect_and_connect(true).unwrap()
        };
        assert!(conn.close_reason().is_none());
        // Mark passport stale (>24h) so next `elect_and_connect` refreshes `PeerDirectory` -> evicts `hub_pc`!
        {
            let mut slot = session.p2p.lock().unwrap();
            let st = slot.as_mut().unwrap();
            st.cached_cloud_peers = None;
            st.passport_refreshed_at_unix = 1;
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
        let _ = evil_pc;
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

        let sk = ime_p2p_quic::ClientSigningKey::generate("ck-401").unwrap();
        let p1 = test_make_passport("p1", now_unix_secs() + 86_400 * 10);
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

        // Case A: HTTP 401 from cloud `get_peers` -> verifies against `imehub /passport/refresh` -> 401 revokes!
        let (hub_url_peers, hit_peers, done_peers, srv_peers) = spawn_401_hub("/api/v1/ime/peers");
        let mut blob_a = DeviceCredentialsBlob::new_unlinked([0x01; 16], &mob_id);
        blob_a.hub_base_url = hub_url_peers.clone();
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
            test_seed_cloud_state(st, &sk, &hub_url_peers, &p1);
            st.cached_cloud_peers = Some((
                Instant::now(),
                vec![make_relay_test_entry(
                    hub_uuid,
                    "Hub-PC",
                    true,
                    true,
                    vec![srv_addr.to_string()],
                    Vec::new(),
                    None,
                    NatType::Cone,
                    &hub_url_peers,
                )],
            ));
            st.elect_and_connect(true).unwrap()
        };
        assert!(active_conn_a.close_reason().is_none());
        {
            let mut slot = session_a.p2p.lock().unwrap();
            let st = slot.as_mut().unwrap();
            st.cached_cloud_peers = None;
            assert!(st.elect_and_connect(true).is_err());
            assert!(st.device_token.is_none());
            assert!(st.passport.is_none());
            assert!(st.hub_client.is_none());
            assert!(st.cached_cloud_peers.is_none());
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

        // Case B: HTTP 401 from cloud `request_punch` -> verifies against `imehub /passport/refresh` -> 401 revokes!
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
        blob_b.hub_base_url = hub_url_punch.clone();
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
            test_seed_cloud_state(st, &sk, &hub_url_punch, &p1);
            st.cached_cloud_peers = Some((
                Instant::now(),
                vec![make_relay_test_entry(
                    hub_uuid,
                    "Hub-PC",
                    true,
                    true,
                    vec![srv_addr.to_string()],
                    Vec::new(),
                    None,
                    NatType::Cone,
                    &hub_url_punch,
                )],
            ));
            st.elect_and_connect(true).unwrap()
        };
        assert!(active_conn_b.close_reason().is_none());
        {
            let mut slot = session_b.p2p.lock().unwrap();
            let st = slot.as_mut().unwrap();
            st.cached_cloud_peers = Some((
                Instant::now(),
                vec![make_relay_test_entry(
                    hub_uuid,
                    "Hub-PC",
                    true,
                    true,
                    Vec::new(),
                    Vec::new(),
                    Some(dead_udp.to_string()),
                    NatType::Cone,
                    &hub_url_punch,
                )],
            ));
            assert!(
                st.elect_and_connect_with_stun(true, Some(vec![stun_addr]))
                    .is_err()
            );
            assert!(st.device_token.is_none());
            assert!(st.passport.is_none());
            assert!(st.hub_client.is_none());
            assert!(st.cached_cloud_peers.is_none());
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

    fn test_sha1(data: &[u8]) -> [u8; 20] {
        let mut h0: u32 = 0x6745_2301;
        let mut h1: u32 = 0xEFCD_AB89;
        let mut h2: u32 = 0x98BA_DCFE;
        let mut h3: u32 = 0x1032_5476;
        let mut h4: u32 = 0xC3D2_E1F0;
        let bit_len = (data.len() as u64) * 8;
        let mut msg = data.to_vec();
        msg.push(0x80);
        while (msg.len() % 64) != 56 {
            msg.push(0);
        }
        msg.extend_from_slice(&bit_len.to_be_bytes());
        for chunk in msg.chunks_exact(64) {
            let mut w = [0_u32; 80];
            for (i, word) in chunk.chunks_exact(4).enumerate() {
                w[i] = u32::from_be_bytes([word[0], word[1], word[2], word[3]]);
            }
            for i in 16..80 {
                w[i] = (w[i - 3] ^ w[i - 8] ^ w[i - 14] ^ w[i - 16]).rotate_left(1);
            }
            let (mut a, mut b, mut c, mut d, mut e) = (h0, h1, h2, h3, h4);
            for (i, &wi) in w.iter().enumerate() {
                let (f, k) = match i {
                    0..=19 => ((b & c) | ((!b) & d), 0x5A82_7999_u32),
                    20..=39 => (b ^ c ^ d, 0x6ED9_EBA1_u32),
                    40..=59 => ((b & c) | (b & d) | (c & d), 0x8F1B_BCDC_u32),
                    _ => (b ^ c ^ d, 0xCA62_C1D6_u32),
                };
                let temp = a
                    .rotate_left(5)
                    .wrapping_add(f)
                    .wrapping_add(e)
                    .wrapping_add(k)
                    .wrapping_add(wi);
                e = d;
                d = c;
                c = b.rotate_left(30);
                b = a;
                a = temp;
            }
            h0 = h0.wrapping_add(a);
            h1 = h1.wrapping_add(b);
            h2 = h2.wrapping_add(c);
            h3 = h3.wrapping_add(d);
            h4 = h4.wrapping_add(e);
        }
        let mut out = [0_u8; 20];
        out[0..4].copy_from_slice(&h0.to_be_bytes());
        out[4..8].copy_from_slice(&h1.to_be_bytes());
        out[8..12].copy_from_slice(&h2.to_be_bytes());
        out[12..16].copy_from_slice(&h3.to_be_bytes());
        out[16..20].copy_from_slice(&h4.to_be_bytes());
        out
    }

    fn make_relay_test_peer(
        id: [u8; 16],
        name: &str,
        kp: &MlDsa87Identity,
        hub_only: bool,
    ) -> TrustedPeer {
        TrustedPeer {
            device_id: id,
            device_name: name.to_owned(),
            platform: PlatformKind::Windows,
            can_serve_compute: true,
            pubkey_sha384: kp.fingerprint_sha384().to_vec(),
            mldsa87_pubkey: kp.public_key_bytes().to_vec(),
            mdns_secret: None,
            hub_only,
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn make_relay_test_entry(
        id: [u8; 16],
        name: &str,
        online: bool,
        can_serve_compute: bool,
        lan: Vec<String>,
        v6: Vec<String>,
        stun: Option<String>,
        nat_type: NatType,
        signal_base_url: &str,
    ) -> MergedCloudPeer {
        MergedCloudPeer {
            device_id: id,
            device_name: name.to_owned(),
            can_serve_compute,
            online,
            lan_addrs: lan,
            ipv6_addrs: v6,
            stun_ipv4: stun,
            nat_type,
            infer_benchmark_ms: 4,
            on_ac_power: true,
            signal_base_url: signal_base_url.to_owned(),
        }
    }

    fn encode_ws_server_frame(opcode: u8, payload: &[u8]) -> Vec<u8> {
        let mut out = Vec::with_capacity(payload.len() + 4);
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

    async fn read_ws_client_frame<R: tokio::io::AsyncRead + Unpin>(
        stream: &mut R,
    ) -> Option<(u8, Vec<u8>)> {
        use tokio::io::AsyncReadExt as _;
        let mut hdr = [0_u8; 2];
        stream.read_exact(&mut hdr).await.ok()?;
        let opcode = hdr[0] & 0x0F;
        let masked = (hdr[1] & 0x80) != 0;
        assert!(masked, "client WS frame must be masked");
        let len7 = hdr[1] & 0x7F;
        let len = match len7 {
            0..=125 => len7 as usize,
            126 => {
                let mut ext = [0_u8; 2];
                stream.read_exact(&mut ext).await.ok()?;
                u16::from_be_bytes(ext) as usize
            }
            _ => return None,
        };
        let mut mask = [0_u8; 4];
        stream.read_exact(&mut mask).await.ok()?;
        let mut payload = vec![0_u8; len];
        stream.read_exact(&mut payload).await.ok()?;
        for (i, b) in payload.iter_mut().enumerate() {
            *b ^= mask[i & 3];
        }
        Some((opcode, payload))
    }

    async fn read_async_http_headers(stream: &mut tokio::net::TcpStream) -> (String, Vec<u8>) {
        use tokio::io::AsyncReadExt as _;
        let mut buf = Vec::with_capacity(1024);
        let mut tmp = [0_u8; 1024];
        loop {
            if let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
                let hdr = String::from_utf8_lossy(&buf[..pos]).into_owned();
                let body_start = pos + 4;
                let content_len = hdr
                    .lines()
                    .find_map(|l| {
                        let (k, v) = l.split_once(':')?;
                        k.trim()
                            .eq_ignore_ascii_case("Content-Length")
                            .then(|| v.trim().parse::<usize>().ok())?
                    })
                    .unwrap_or(0);
                while buf.len() < body_start + content_len {
                    let n = stream.read(&mut tmp).await.unwrap_or(0);
                    if n == 0 {
                        break;
                    }
                    buf.extend_from_slice(&tmp[..n]);
                }
                return (hdr, buf[body_start..].to_vec());
            }
            let n = stream.read(&mut tmp).await.unwrap_or(0);
            if n == 0 {
                return (String::from_utf8_lossy(&buf).into_owned(), Vec::new());
            }
            buf.extend_from_slice(&tmp[..n]);
        }
    }

    fn ws_accept_from_request(headers: &str) -> String {
        let key = headers
            .lines()
            .find_map(|l| {
                let (k, v) = l.split_once(':')?;
                k.trim()
                    .eq_ignore_ascii_case("Sec-WebSocket-Key")
                    .then(|| v.trim().to_owned())
            })
            .expect("Sec-WebSocket-Key header");
        let combined = format!("{key}258EAFA5-E914-47DA-95CA-C5AB0DC85B11");
        BASE64_STD.encode(test_sha1(combined.as_bytes()))
    }

    #[test]
    fn dial_targets_filter_virtual_relay_addrs_and_keep_relay_only_compute_peer() {
        assert!(!is_punch_candidate_ip_allowed("198.18.0.1".parse().unwrap()));
        assert!(!is_punch_candidate_ip_allowed("198.19.255.254".parse().unwrap()));
        assert!(!is_punch_candidate_ip_allowed("::ffff:198.18.0.5".parse().unwrap()));

        let pc1 = MlDsa87Identity::generate().unwrap();
        let pc2 = MlDsa87Identity::generate().unwrap();
        let pc3 = MlDsa87Identity::generate().unwrap();
        let pc4 = MlDsa87Identity::generate().unwrap();

        let spoofed = make_relay_test_entry(
            [0x11; 16],
            "Spoofed-PC",
            true,
            true,
            vec![
                "198.18.0.1:41890".to_owned(),
                "[::ffff:198.19.1.2]:41890".to_owned(),
                "192.168.1.10:41890".to_owned(),
            ],
            vec![
                "[::ffff:198.18.2.3]:41890".to_owned(),
                "[2001:db8::1]:41890".to_owned(),
            ],
            Some("198.19.0.5:41890".to_owned()),
            NatType::Cone,
            "http://127.0.0.1:9999",
        );
        let relay_only = make_relay_test_entry(
            [0x22; 16],
            "Relay-Only-PC",
            true,
            true,
            Vec::new(),
            Vec::new(),
            None,
            NatType::Cone,
            "http://127.0.0.1:9999",
        );
        let offline = make_relay_test_entry(
            [0x33; 16],
            "Offline-PC",
            false,
            true,
            Vec::new(),
            Vec::new(),
            None,
            NatType::Cone,
            "http://127.0.0.1:9999",
        );
        let non_compute = make_relay_test_entry(
            [0x44; 16],
            "Phone-Peer",
            true,
            false,
            vec!["192.168.1.99:41890".to_owned()],
            Vec::new(),
            None,
            NatType::Cone,
            "http://127.0.0.1:9999",
        );
        let _ = (&pc2, &pc3, &pc4);

        let fake_primary: SocketAddr = "198.18.0.9:41890".parse().unwrap();
        let fake_extra: SocketAddr = "198.19.0.10:41890".parse().unwrap();
        let targets = build_dial_targets(
            Some(fake_primary),
            &[fake_extra],
            &[],
            &HashMap::new(),
            Some(&[spoofed, relay_only, offline, non_compute]),
            true,
        );
        assert_eq!(targets.len(), 2);

        let t1 = targets.iter().find(|t| t.device_id == Some([0x11; 16])).unwrap();
        assert_eq!(t1.lan_addrs, vec!["192.168.1.10:41890".parse::<SocketAddr>().unwrap()]);
        assert_eq!(t1.ipv6_addrs, vec!["[2001:db8::1]:41890".parse::<SocketAddr>().unwrap()]);
        assert!(t1.stun_v4.is_none());
        assert_eq!(t1.relay_target, Some([0x11; 16]));

        let t2 = targets.iter().find(|t| t.device_id == Some([0x22; 16])).unwrap();
        assert!(t2.lan_addrs.is_empty());
        assert!(t2.ipv6_addrs.is_empty());
        assert!(t2.stun_v4.is_none());
        assert_eq!(t2.relay_target, Some([0x22; 16]));

        // When `cloud_relay_available == false`, relay-only compute peers are dropped and
        // remaining peers carry `relay_target == None`.
        let no_relay_entry = make_relay_test_entry(
            [0x55; 16],
            "Relay-Only-Disabled",
            true,
            true,
            Vec::new(),
            Vec::new(),
            None,
            NatType::Cone,
            "http://127.0.0.1:9999",
        );
        let with_lan_entry = make_relay_test_entry(
            [0x66; 16],
            "Lan-Only-No-Relay",
            true,
            true,
            vec!["192.168.1.11:41890".to_owned()],
            Vec::new(),
            None,
            NatType::Cone,
            "http://127.0.0.1:9999",
        );
        let no_relay_targets = build_dial_targets(
            None,
            &[],
            &[],
            &HashMap::new(),
            Some(&[no_relay_entry, with_lan_entry]),
            false,
        );
        assert_eq!(no_relay_targets.len(), 1);
        assert_eq!(no_relay_targets[0].device_id, Some([0x66; 16]));
        assert_eq!(no_relay_targets[0].relay_target, None);

        // Offline QR-only primary_lan never gets a relay_target.
        let qr_only_addr: SocketAddr = "192.168.1.77:41890".parse().unwrap();
        let qr_targets = build_dial_targets(Some(qr_only_addr), &[], &[], &HashMap::new(), None, false);
        assert_eq!(qr_targets.len(), 1);
        assert_eq!(qr_targets[0].relay_target, None);

        // Session configuration entry points reject 198.18.0.0/15 as well.
        let mob_id = MlDsa87Identity::generate().unwrap();
        let mut blob = DeviceCredentialsBlob::new_unlinked([0x01; 16], &mob_id);
        blob.trusted_peers.push(make_relay_test_peer([0x11; 16], "PC", &pc1, false));
        let creds = blob.to_json_bytes().unwrap();
        let session = MobileImeSession::new(RunMode::SmartCollaborative).unwrap();
        assert!(session.configure_p2p_peer(creds.clone(), "198.18.0.1:41890".to_owned()).is_err());
        session.configure_p2p_peer(creds, "127.0.0.1:41890".to_owned()).unwrap();
        assert!(session.update_peer_addr("198.19.255.1:41890".to_owned()).is_err());
        session.add_lan_peer_candidates(vec![
            "198.18.0.2:41890".to_owned(),
            "[::ffff:198.18.0.3]:41890".to_owned(),
        ]);
        let guard = session.p2p.lock().unwrap();
        assert!(guard.as_ref().unwrap().extra_lan_addrs.is_empty());
    }

    #[test]
    fn race_priority_lan_skips_relay_direct_fail_starts_relay_immediately_and_stun_timeout_degrades() {
        use std::net::{TcpListener, UdpSocket};

        let mob_id = MlDsa87Identity::generate().unwrap();
        let pc_id = MlDsa87Identity::generate().unwrap();
        let pc_uuid = [0xAA; 16];
        let token = [0x42; DEVICE_TOKEN_BYTES];

        let rt = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(1)
            .enable_all()
            .build()
            .unwrap();
        let server = {
            let _g = rt.enter();
            ime_p2p_quic::P2pServer::bind(
                SocketAddr::from((Ipv4Addr::LOCALHOST, 0)),
                &pc_id,
                TrustPolicy::PinnedPubkeys(vec![mob_id.public_key_array()]),
            )
            .unwrap()
        };
        let srv_addr = server.local_addr().unwrap();
        let stop_srv = Arc::new(AtomicBool::new(false));
        let stop_srv_bg = Arc::clone(&stop_srv);
        let accept_task = rt.spawn(async move {
            while !stop_srv_bg.load(Ordering::Acquire) {
                if let Ok(Ok(Some(conn))) =
                    tokio::time::timeout(Duration::from_millis(200), server.accept()).await
                {
                    tokio::spawn(async move {
                        if let Ok(Ok((mut send, mut recv))) =
                            tokio::time::timeout(Duration::from_secs(2), conn.accept_bi()).await
                        {
                            if let Ok(env) =
                                read_envelope_frame(&mut recv, ime_p2p_quic::MAX_PROBE_ENVELOPE_BYTES)
                                    .await
                            {
                                if env.kind == ime_p2p_quic::PROBE_PING_KIND {
                                    let ping: ime_p2p_quic::ProbePingV1 =
                                        serde_json::from_str(&env.body).unwrap();
                                    let pong = ime_p2p_quic::ProbePongV1 {
                                        client_ts_us: ping.client_ts_us,
                                        device_name: "LAN-PC".to_owned(),
                                        infer_benchmark_ms: 3,
                                        on_ac_power: true,
                                        has_neural: true,
                                        clipboard_sync_enabled: false,
                                        max_rank_candidate_chars: Some(MAX_RANK_CANDIDATE_CHARS as u8),
                                    };
                                    let reply = SyncEnvelope {
                                        kind: ime_p2p_quic::PROBE_PONG_KIND.to_owned(),
                                        revision: 1,
                                        body: serde_json::to_string(&pong).unwrap(),
                                    };
                                    let _ = write_envelope_frame_with_limit(
                                        &mut send,
                                        &reply,
                                        ime_p2p_quic::MAX_PROBE_ENVELOPE_BYTES,
                                    )
                                    .await;
                                    let _ = send.finish();
                                }
                            }
                        }
                        let _ = tokio::time::timeout(Duration::from_secs(3), conn.closed()).await;
                    });
                }
            }
            server.close();
        });

        let relay_hits = Arc::new(AtomicU64::new(0));
        let punch_body = Arc::new(Mutex::new(None::<String>));
        let hub_done = Arc::new(AtomicBool::new(false));
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let hub_url = format!("http://{}", listener.local_addr().unwrap());
        let relay_hits_srv = Arc::clone(&relay_hits);
        let punch_body_srv = Arc::clone(&punch_body);
        let hub_done_srv = Arc::clone(&hub_done);
        let hub_thread = std::thread::spawn(move || {
            listener.set_nonblocking(true).unwrap();
            let deadline = Instant::now() + Duration::from_secs(10);
            while !hub_done_srv.load(Ordering::Acquire) && Instant::now() < deadline {
                match listener.accept() {
                    Ok((mut stream, _)) => {
                        let _ = stream.set_nonblocking(false);
                        let req = read_mock_http_request(&mut stream);
                        if req.contains("/api/v1/ime/relay/open") {
                            relay_hits_srv.fetch_add(1, Ordering::AcqRel);
                            write_mock_http_response(
                                &mut stream,
                                "404 Not Found",
                                r#"{"error":{"code":"peer_offline"}}"#,
                            );
                        } else if req.contains("/api/v1/ime/punch") {
                            let body = req.split_once("\r\n\r\n").map(|(_, b)| b.to_owned()).unwrap_or_default();
                            *punch_body_srv.lock().unwrap() = Some(body);
                            write_mock_http_response(&mut stream, "200 OK", r#"{"queued":true}"#);
                        } else {
                            write_mock_http_response(&mut stream, "404 Not Found", "{}");
                        }
                    }
                    Err(ref e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                        std::thread::sleep(Duration::from_millis(5));
                    }
                    Err(_) => break,
                }
            }
        });

        let sk = ime_p2p_quic::ClientSigningKey::generate("ck-race").unwrap();
        let p1 = test_make_passport("race-p1", now_unix_secs() + 86_400 * 10);
        let mut blob = DeviceCredentialsBlob::new_unlinked([0x01; 16], &mob_id);
        blob.hub_base_url = hub_url.clone();
        blob.device_token = Some(token);
        blob.trusted_peers.push(make_relay_test_peer(pc_uuid, "LAN-PC", &pc_id, true));
        let session = MobileImeSession::new(RunMode::SmartCollaborative).unwrap();
        session.configure_p2p_peer(blob.to_json_bytes().unwrap(), String::new()).unwrap();
        {
            let mut slot = session.p2p.lock().unwrap();
            test_seed_cloud_state(slot.as_mut().unwrap(), &sk, &hub_url, &p1);
        }

        // (a) Fast LAN connect must emit ZERO `/relay/open` requests.
        {
            let mut slot = session.p2p.lock().unwrap();
            let st = slot.as_mut().unwrap();
            st.cached_cloud_peers = Some((
                Instant::now(),
                vec![make_relay_test_entry(
                    pc_uuid,
                    "LAN-PC",
                    true,
                    true,
                    vec![srv_addr.to_string()],
                    Vec::new(),
                    None,
                    NatType::Cone,
                    &hub_url,
                )],
            ));
            let _ = st.elect_and_connect(true).expect("fast LAN connect");
            let info = st.active_peer.clone().unwrap();
            assert_eq!(info.channel, "LAN");
            assert!(info.is_lan);
            st.close_active_conn(b"done");
            st.cached_lan_addrs.clear();
        }
        assert_eq!(relay_hits.load(Ordering::Acquire), 0);

        // (b) When all direct paths fail immediately, `/relay/open` starts immediately (< 600ms, well below 1200ms).
        {
            let mut slot = session.p2p.lock().unwrap();
            let st = slot.as_mut().unwrap();
            st.client_v6 = None;
            st.cached_cloud_peers = Some((
                Instant::now(),
                vec![make_relay_test_entry(
                    pc_uuid,
                    "LAN-PC",
                    true,
                    true,
                    Vec::new(),
                    vec!["[::1]:41890".to_owned()],
                    None,
                    NatType::Cone,
                    &hub_url,
                )],
            ));
            let started = Instant::now();
            let _ = st.elect_and_connect(true);
            let elapsed = started.elapsed();
            assert_eq!(relay_hits.load(Ordering::Acquire), 1);
            assert!(
                elapsed < Duration::from_millis(600),
                "expected immediate relay fallback, took {elapsed:?}"
            );
        }

        // (c) Partial STUN (1 responsive + 1 silent -> `NatType::Unknown`) MUST still attempt
        // direct `/punch` and connect directly to `pc_v4` with channel == "STUN"!
        let silent_stun = UdpSocket::bind("127.0.0.1:0").unwrap();
        let silent_stun_addr = silent_stun.local_addr().unwrap();
        let ok_stun = UdpSocket::bind("127.0.0.1:0").unwrap();
        let ok_stun_addr = ok_stun.local_addr().unwrap();
        let stun_stop = Arc::new(AtomicBool::new(false));
        let stun_stop_bg = Arc::clone(&stun_stop);
        let stun_srv = std::thread::spawn(move || {
            ok_stun.set_nonblocking(true).unwrap();
            let mut pkt = [0_u8; 128];
            while !stun_stop_bg.load(Ordering::Acquire) {
                match ok_stun.recv_from(&mut pkt) {
                    Ok((n, from)) if n == ime_p2p_quic::STUN_REQ_BYTES => {
                        let mut tx_id = [0_u8; 16];
                        tx_id.copy_from_slice(&pkt[8..24]);
                        let resp = ime_p2p_quic::encode_probe_response(from, tx_id);
                        let _ = ok_stun.send_to(&resp, from);
                    }
                    Err(ref e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                        std::thread::sleep(Duration::from_millis(5));
                    }
                    _ => {}
                }
            }
        });
        {
            let mut slot = session.p2p.lock().unwrap();
            let st = slot.as_mut().unwrap();
            st.self_stun_cache = None;
            st.cached_cloud_peers = Some((
                Instant::now(),
                vec![make_relay_test_entry(
                    pc_uuid,
                    "LAN-PC",
                    true,
                    true,
                    Vec::new(),
                    Vec::new(),
                    Some(srv_addr.to_string()),
                    NatType::Cone,
                    &hub_url,
                )],
            ));
            let _ = st
                .elect_and_connect_with_stun(true, Some(vec![ok_stun_addr, silent_stun_addr]))
                .expect("partial STUN (unknown NAT) must still connect direct pc_v4");
            let info = st.active_peer.clone().unwrap();
            assert_eq!(info.channel, "STUN");
            assert!(!info.is_lan);
            assert_eq!(st.last_nat_type, NatType::Unknown);
            st.close_active_conn(b"done");
        }
        let body = punch_body.lock().unwrap().clone().expect("punch request sent");
        let parsed: serde_json::Value = serde_json::from_str(&body).unwrap();
        assert_eq!(parsed.get("nat_type").and_then(|v| v.as_str()), Some("unknown"));
        stun_stop.store(true, Ordering::Release);
        let _ = stun_srv.join();

        drop(silent_stun);
        hub_done.store(true, Ordering::Release);
        stop_srv.store(true, Ordering::Release);
        let _ = hub_thread.join();
        rt.block_on(async {
            let _ = accept_task.await;
        });
        drop(rt);
    }

    #[test]
    fn open_relay_only_401_triggers_hub_unauthorized_and_other_statuses_do_not() {
        use std::net::TcpListener;

        let mob_id = MlDsa87Identity::generate().unwrap();
        let pc_id = MlDsa87Identity::generate().unwrap();
        let pc_uuid = [0xBB; 16];
        let token = [0x77; DEVICE_TOKEN_BYTES];
        let expected_sha = encode_hex(&sha384_bytes(&token));
        let session_id = "abcdefghijklmnopqrstuvwxyz0123456789ABCDEFG";
        assert_eq!(session_id.len(), 43);

        let sk = ime_p2p_quic::ClientSigningKey::generate("ck-or401").unwrap();
        let p1 = test_make_passport("or-p1", now_unix_secs() + 86_400 * 10);
        let spawn_status_hub = |open_status: &'static str, ws_status: Option<&'static str>| {
            let listener = TcpListener::bind("127.0.0.1:0").unwrap();
            let base_url = format!("http://{}", listener.local_addr().unwrap());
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
                            if req.contains("/api/v1/ime/relay/open") {
                                if open_status == "200 OK" {
                                    let body = format!(
                                        r#"{{"session_id":"{session_id}","relay_id":"jp-test-1","ws_path":"/api/v1/ime/relay?session={session_id}","max_frame_bytes":2048,"pair_timeout_s":10,"idle_timeout_s":60,"max_lifetime_s":1800}}"#
                                    );
                                    write_mock_http_response(&mut stream, "200 OK", &body);
                                } else {
                                    write_mock_http_response(
                                        &mut stream,
                                        open_status,
                                        r#"{"error":{"code":"err","message":"msg"}}"#,
                                    );
                                }
                            } else if req.contains("/api/v1/ime/passport/refresh") {
                                write_mock_http_response(
                                    &mut stream,
                                    "401 Unauthorized",
                                    r#"{"error":{"code":"unauthorized","message":"revoked"}}"#,
                                );
                            } else if let Some(ws_st) = ws_status {
                                write_mock_http_response(&mut stream, ws_st, "unauthorized");
                            } else {
                                write_mock_http_response(&mut stream, "404 Not Found", "{}");
                            }
                        }
                        Err(ref e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                            std::thread::sleep(Duration::from_millis(5));
                        }
                        Err(_) => break,
                    }
                }
            });
            (base_url, done, handle)
        };

        for status in [
            "403 Forbidden",
            "404 Not Found",
            "405 Method Not Allowed",
            "429 Too Many Requests",
            "503 Service Unavailable",
        ] {
            let (hub_url, done, srv) = spawn_status_hub(status, None);
            let mut blob = DeviceCredentialsBlob::new_unlinked([0x01; 16], &mob_id);
            blob.hub_base_url = hub_url.clone();
            blob.device_token = Some(token);
            blob.trusted_peers.push(make_relay_test_peer(pc_uuid, "PC", &pc_id, true));
            let session = MobileImeSession::new(RunMode::SmartCollaborative).unwrap();
            session.configure_p2p_peer(blob.to_json_bytes().unwrap(), String::new()).unwrap();
            {
                let mut slot = session.p2p.lock().unwrap();
                let st = slot.as_mut().unwrap();
                test_seed_cloud_state(st, &sk, &hub_url, &p1);
                st.cached_cloud_peers = Some((
                    Instant::now(),
                    vec![make_relay_test_entry(
                        pc_uuid,
                        "PC",
                        true,
                        true,
                        Vec::new(),
                        Vec::new(),
                        None,
                        NatType::Cone,
                        &hub_url,
                    )],
                ));
                assert!(st.elect_and_connect(true).is_err(), "{status} should fail dial");
                assert!(st.device_token.is_some(), "{status} must NOT unlink device_token");
                assert!(st.hub_client.is_some(), "{status} must NOT drop hub_client");
            }
            assert!(
                session.take_hub_unauthorized_token_sha384().is_none(),
                "{status} must NOT emit unauthorized digest"
            );
            done.store(true, Ordering::Release);
            let _ = srv.join();
        }

        // 401 on POST /relay/open -> verifies with `imehub /passport/refresh` (401) -> MUST unlink and emit SHA-384 digest.
        let (hub_url, done, srv) = spawn_status_hub("401 Unauthorized", None);
        let mut blob = DeviceCredentialsBlob::new_unlinked([0x01; 16], &mob_id);
        blob.hub_base_url = hub_url.clone();
        blob.device_token = Some(token);
        blob.trusted_peers.push(make_relay_test_peer(pc_uuid, "PC", &pc_id, true));
        let session = MobileImeSession::new(RunMode::SmartCollaborative).unwrap();
        session.configure_p2p_peer(blob.to_json_bytes().unwrap(), String::new()).unwrap();
        {
            let mut slot = session.p2p.lock().unwrap();
            let st = slot.as_mut().unwrap();
            test_seed_cloud_state(st, &sk, &hub_url, &p1);
            st.cached_cloud_peers = Some((
                Instant::now(),
                vec![make_relay_test_entry(
                    pc_uuid,
                    "PC",
                    true,
                    true,
                    Vec::new(),
                    Vec::new(),
                    None,
                    NatType::Cone,
                    &hub_url,
                )],
            ));
            assert!(st.elect_and_connect(true).is_err());
            assert!(st.device_token.is_none());
            assert!(st.hub_client.is_none());
        }
        assert_eq!(session.take_hub_unauthorized_token_sha384(), Some(expected_sha.clone()));
        done.store(true, Ordering::Release);
        let _ = srv.join();

        // 401 on WS upgrade -> verifies with `imehub /passport/refresh` (401) -> MUST also unlink and emit SHA-384 digest.
        let (hub_url, done, srv) = spawn_status_hub("200 OK", Some("401 Unauthorized"));
        let mut blob = DeviceCredentialsBlob::new_unlinked([0x01; 16], &mob_id);
        blob.hub_base_url = hub_url.clone();
        blob.device_token = Some(token);
        blob.trusted_peers.push(make_relay_test_peer(pc_uuid, "PC", &pc_id, true));
        let session = MobileImeSession::new(RunMode::SmartCollaborative).unwrap();
        session.configure_p2p_peer(blob.to_json_bytes().unwrap(), String::new()).unwrap();
        {
            let mut slot = session.p2p.lock().unwrap();
            let st = slot.as_mut().unwrap();
            test_seed_cloud_state(st, &sk, &hub_url, &p1);
            st.cached_cloud_peers = Some((
                Instant::now(),
                vec![make_relay_test_entry(
                    pc_uuid,
                    "PC",
                    true,
                    true,
                    Vec::new(),
                    Vec::new(),
                    None,
                    NatType::Cone,
                    &hub_url,
                )],
            ));
            assert!(st.elect_and_connect(true).is_err());
            assert!(st.device_token.is_none());
            assert!(st.hub_client.is_none());
        }
        assert_eq!(session.take_hub_unauthorized_token_sha384(), Some(expected_sha));
        done.store(true, Ordering::Release);
        let _ = srv.join();
    }

    #[test]
    fn cooldown_exponential_backoff_and_reset_semantics() {
        let mob_id = MlDsa87Identity::generate().unwrap();
        let pc_id = MlDsa87Identity::generate().unwrap();
        let mut blob = DeviceCredentialsBlob::new_unlinked([0x01; 16], &mob_id);
        blob.trusted_peers.push(make_relay_test_peer([0xCC; 16], "PC", &pc_id, false));
        let creds = blob.to_json_bytes().unwrap();

        let rt = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(1)
            .enable_all()
            .build()
            .unwrap();
        let server = {
            let _g = rt.enter();
            ime_p2p_quic::P2pServer::bind(
                SocketAddr::from((Ipv4Addr::LOCALHOST, 0)),
                &pc_id,
                TrustPolicy::PinnedPubkeys(vec![mob_id.public_key_array()]),
            )
            .unwrap()
        };
        let srv_addr = server.local_addr().unwrap();
        let (stop_tx, mut stop_rx) = tokio::sync::oneshot::channel::<()>();
        let accept_task = rt.spawn(async move {
            let mut conns = Vec::new();
            loop {
                tokio::select! {
                    _ = &mut stop_rx => break,
                    res = server.accept() => {
                        match res {
                            Ok(Some(conn)) => conns.push(conn),
                            _ => break,
                        }
                    }
                }
            }
            for conn in conns {
                conn.close(0u32.into(), b"test-done");
            }
            server.close();
        });

        let session = MobileImeSession::new(RunMode::SmartCollaborative).unwrap();
        session.configure_p2p_peer(creds.clone(), "[::1]:41890".to_owned()).unwrap();
        // Force immediate fail via incompatible v6 target with no v6 client.
        {
            let mut slot = session.p2p.lock().unwrap();
            slot.as_mut().unwrap().client_v6 = None;
        }

        let expected = [5_u64, 15, 30, 60, 60];
        for (i, &secs) in expected.iter().enumerate() {
            let rem = {
                let mut slot = session.p2p.lock().unwrap();
                let st = slot.as_mut().unwrap();
                assert!(st.elect_and_connect(true).is_err());
                assert_eq!(st.consecutive_dial_failures, (i + 1) as u32);
                st.cooldown_until.unwrap().saturating_duration_since(Instant::now())
            };
            assert!(
                rem > Duration::from_secs(secs - 2) && rem <= Duration::from_secs(secs),
                "step {i}: expected ~{secs}s cooldown, got {rem:?}"
            );
            if i == 0 {
                // `sleep_p2p()` MUST NOT reset `consecutive_dial_failures` or `cooldown_until`.
                session.sleep_p2p();
                let slot = session.p2p.lock().unwrap();
                let st = slot.as_ref().unwrap();
                assert_eq!(st.consecutive_dial_failures, 1);
                assert!(st.cooldown_until.is_some());
            }
        }

        // `notify_network_changed()` resets counter and cooldown.
        session.notify_network_changed();
        {
            let mut slot = session.p2p.lock().unwrap();
            let st = slot.as_mut().unwrap();
            assert_eq!(st.consecutive_dial_failures, 0);
            assert!(st.cooldown_until.is_none());
            st.client_v6 = None;
            assert!(st.elect_and_connect(true).is_err());
            assert_eq!(st.consecutive_dial_failures, 1);
        }

        // `update_peer_addr()` resets counter and cooldown.
        session.update_peer_addr("[::1]:41891".to_owned()).unwrap();
        {
            let mut slot = session.p2p.lock().unwrap();
            let st = slot.as_mut().unwrap();
            assert_eq!(st.consecutive_dial_failures, 0);
            assert!(st.cooldown_until.is_none());
            assert!(st.elect_and_connect(true).is_err());
            assert_eq!(st.consecutive_dial_failures, 1);
        }

        // `configure_p2p_peer()` resets counter and cooldown.
        session.configure_p2p_peer(creds, "[::1]:41890".to_owned()).unwrap();
        {
            let mut slot = session.p2p.lock().unwrap();
            let st = slot.as_mut().unwrap();
            st.client_v6 = None;
            assert_eq!(st.consecutive_dial_failures, 0);
            assert!(st.cooldown_until.is_none());
            assert!(st.elect_and_connect(true).is_err());
            assert_eq!(st.consecutive_dial_failures, 1);
        }

        // Connection success via `drift_reelect_peer()` resets counter and cooldown.
        {
            let mut slot = session.p2p.lock().unwrap();
            slot.as_mut().unwrap().peer_addr = Some(srv_addr);
        }
        assert!(session.drift_reelect_peer());
        {
            let slot = session.p2p.lock().unwrap();
            let st = slot.as_ref().unwrap();
            assert_eq!(st.consecutive_dial_failures, 0);
            assert!(st.cooldown_until.is_none());
        }

        // `wakeup_peer_force()` bypasses active cooldown and resets failure counter on success.
        {
            let mut slot = session.p2p.lock().unwrap();
            let st = slot.as_mut().unwrap();
            st.client_v6 = None;
            st.peer_addr = Some("[::1]:41890".parse().unwrap());
            st.close_active_conn(b"test-force-reset");
            assert!(st.elect_and_connect(true).is_err());
            assert_eq!(st.consecutive_dial_failures, 1);
            assert!(st.cooldown_until.is_some());
        }
        assert!(
            session.p2p_reconnect_cooldown_ms() > 0,
            "active cooldown must be reported to UI"
        );
        // Normal `wakeup_peer()` must still respect active cooldown even if peer_addr is valid now.
        {
            let mut slot = session.p2p.lock().unwrap();
            slot.as_mut().unwrap().peer_addr = Some(srv_addr);
        }
        assert!(
            !session.wakeup_peer(),
            "regular wakeup_peer must stay gated during active cooldown"
        );
        // Manual `wakeup_peer_force()` bypasses cooldown and connects immediately.
        assert!(
            session.wakeup_peer_force(),
            "wakeup_peer_force must bypass cooldown and connect immediately"
        );
        assert_eq!(session.p2p_reconnect_cooldown_ms(), 0);

        session.sleep_p2p();
        drop(session);
        let _ = stop_tx.send(());
        rt.block_on(async {
            let _ = accept_task.await;
        });
        drop(rt);
    }

    #[test]
    fn offline_hub_snapshot_and_failed_dial_do_not_pin_cached_hub_peers() {
        let sk = ime_p2p_quic::ClientSigningKey::generate("ck-off").unwrap();
        let mob_id = MlDsa87Identity::generate().unwrap();
        let pc_id = MlDsa87Identity::generate().unwrap();
        let pc_uuid = [0x91; 16];
        let token = [0x77; DEVICE_TOKEN_BYTES];
        let passport = test_make_passport("off", now_unix_secs() + 86_400 * 10);

        let rt = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(1)
            .enable_all()
            .build()
            .unwrap();
        let server = {
            let _g = rt.enter();
            ime_p2p_quic::P2pServer::bind(
                SocketAddr::from((Ipv4Addr::LOCALHOST, 0)),
                &pc_id,
                TrustPolicy::PinnedPubkeys(vec![mob_id.public_key_array()]),
            )
            .unwrap()
        };
        let srv_addr = server.local_addr().unwrap();
        let (close_tx, close_rx) = tokio::sync::oneshot::channel::<()>();
        let accept_task = rt.spawn(async move {
            if let Ok(Some(conn)) = server.accept().await {
                let _ = close_rx.await;
                conn.close(0u32.into(), b"test-done");
            }
            server.close();
        });

        let pc_online_flag = Arc::new(AtomicBool::new(false));
        let peers_hits = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let done = Arc::new(AtomicBool::new(false));
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let hub_addr = listener.local_addr().unwrap();
        let hub_url = format!("http://{hub_addr}");
        listener.set_nonblocking(true).unwrap();
        let pc_id_str = format_uuid(&pc_uuid);
        let self_id_str = format_uuid(&[0x01; 16]);
        let online_srv = Arc::clone(&pc_online_flag);
        let hits_srv = Arc::clone(&peers_hits);
        let done_srv = Arc::clone(&done);
        let srv_lan_str = srv_addr.to_string();
        let hub_thread = std::thread::spawn(move || {
            let deadline = Instant::now() + Duration::from_secs(10);
            while !done_srv.load(Ordering::Acquire) && Instant::now() < deadline {
                match listener.accept() {
                    Ok((mut stream, _)) => {
                        let _ = stream.set_nonblocking(false);
                        let _ = stream.set_read_timeout(Some(Duration::from_secs(2)));
                        let mut buf = [0_u8; 4096];
                        let n = std::io::Read::read(&mut stream, &mut buf).unwrap_or(0);
                        let req = String::from_utf8_lossy(&buf[..n]);
                        if req.contains("/api/v1/ime/peers") {
                            hits_srv.fetch_add(1, Ordering::AcqRel);
                            let is_online = online_srv.load(Ordering::Acquire);
                            let peers_json = if is_online {
                                format!(
                                    r#"[{{"device_id":"{pc_id_str}","lan_addrs":["{srv_lan_str}"],"ipv6_addrs":[],"nat_type":"cone","infer_benchmark_ms":4,"on_ac_power":true,"relay_id":"jp-test-1","signal_ready":true,"updated_at":"2026-12-28T00:00:00Z"}}]"#
                                )
                            } else {
                                "[]".to_owned()
                            };
                            let body = format!(
                                r#"{{"self_device_id":"{self_id_str}","node_id":"jp-test-1","peers":{peers_json}}}"#
                            );
                            let resp = format!(
                                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                                body.len()
                            );
                            let _ = std::io::Write::write_all(&mut stream, resp.as_bytes());
                        }
                    }
                    Err(ref e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                        std::thread::sleep(Duration::from_millis(5));
                    }
                    Err(_) => break,
                }
            }
        });

        let mut blob = DeviceCredentialsBlob::new_unlinked([0x01; 16], &mob_id);
        blob.hub_base_url = hub_url.clone();
        blob.device_token = Some(token);
        blob.trusted_peers
            .push(make_relay_test_peer(pc_uuid, "Hub-PC", &pc_id, true));
        let session = MobileImeSession::new(RunMode::SmartCollaborative).unwrap();
        session
            .configure_p2p_peer(blob.to_json_bytes().unwrap(), String::new())
            .unwrap();
        {
            let mut slot = session.p2p.lock().unwrap();
            test_seed_cloud_state(slot.as_mut().unwrap(), &sk, &hub_url, &passport);
        }

        // First attempt sees PC offline -> must NOT pin cached_cloud_peers for 60s.
        assert!(!session.wakeup_peer());
        assert_eq!(peers_hits.load(Ordering::Acquire), 1);
        {
            let slot = session.p2p.lock().unwrap();
            assert!(
                slot.as_ref().unwrap().cached_cloud_peers.is_none(),
                "offline cloud peer list must not be cached for 60s"
            );
        }

        // PC comes online immediately afterward -> manual force wakeup fetches fresh /peers & connects!
        pc_online_flag.store(true, Ordering::Release);
        assert!(session.wakeup_peer_force());
        assert_eq!(peers_hits.load(Ordering::Acquire), 2);
        assert!(session.active_peer_info().is_some());

        done.store(true, Ordering::Release);
        let _ = close_tx.send(());
        session.sleep_p2p();
        drop(session);
        rt.block_on(async {
            let _ = accept_task.await;
        });
        drop(rt);
        let _ = hub_thread.join();
    }

    #[test]
    fn cancel_p2p_wakeup_aborts_inflight_dial_lock_free_without_touching_conn_or_cooldown() {
        let sk = ime_p2p_quic::ClientSigningKey::generate("ck-cancel").unwrap();
        let mob_id = MlDsa87Identity::generate().unwrap();
        let pc_id = MlDsa87Identity::generate().unwrap();
        let pc_uuid = [0xDD; 16];
        let token = [0x88; DEVICE_TOKEN_BYTES];
        let passport = test_make_passport("cancel", now_unix_secs() + 86_400 * 10);
        let session_id = "0123456789abcdefghijklmnopqrstuvwxyzABCDEFG";

        let hub_rt = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()
            .unwrap();
        let listener = hub_rt.block_on(tokio::net::TcpListener::bind("127.0.0.1:0")).unwrap();
        let hub_url = format!("http://{}", listener.local_addr().unwrap());
        let (stop_tx, stop_rx) = tokio::sync::watch::channel(false);
        let hub_task = hub_rt.spawn(async move {
            use tokio::io::AsyncWriteExt as _;
            let mut stop_rx = stop_rx;
            loop {
                tokio::select! {
                    _ = stop_rx.changed() => break,
                    Ok((mut stream, _)) = listener.accept() => {
                        tokio::spawn(async move {
                            let (hdrs, _) = read_async_http_headers(&mut stream).await;
                            if hdrs.contains("/api/v1/ime/relay/open") {
                                let body = format!(
                                    r#"{{"session_id":"{session_id}","relay_id":"jp-test-1","ws_path":"/api/v1/ime/relay?session={session_id}","max_frame_bytes":2048,"pair_timeout_s":10,"idle_timeout_s":60,"max_lifetime_s":1800}}"#
                                );
                                let resp = format!(
                                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                                    body.len()
                                );
                                let _ = stream.write_all(resp.as_bytes()).await;
                            } else if hdrs.contains("/api/v1/ime/relay?session=") {
                                let accept = ws_accept_from_request(&hdrs);
                                let mut resp = format!(
                                    "HTTP/1.1 101 Switching Protocols\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Accept: {accept}\r\n\r\n"
                                )
                                .into_bytes();
                                resp.extend_from_slice(&encode_ws_server_frame(
                                    0x01,
                                    br#"{"event":"ready"}"#,
                                ));
                                let _ = stream.write_all(&resp).await;
                                // Stall silently so QUIC handshake waits until cancelled.
                                tokio::time::sleep(Duration::from_secs(10)).await;
                            } else if hdrs.contains("/api/v1/ime/peers") {
                                tokio::time::sleep(Duration::from_secs(3)).await;
                            }
                        });
                    }
                }
            }
        });

        let mut blob = DeviceCredentialsBlob::new_unlinked([0x01; 16], &mob_id);
        blob.hub_base_url = hub_url.clone();
        blob.device_token = Some(token);
        blob.trusted_peers.push(make_relay_test_peer(pc_uuid, "PC", &pc_id, true));

        // Case A: cancel an in-flight relay dial after virtual relay slot is allocated.
        let session = Arc::new(MobileImeSession::new(RunMode::SmartCollaborative).unwrap());
        session.configure_p2p_peer(blob.to_json_bytes().unwrap(), String::new()).unwrap();
        let mux_handle = {
            let mut slot = session.p2p.lock().unwrap();
            let st = slot.as_mut().unwrap();
            test_seed_cloud_state(st, &sk, &hub_url, &passport);
            st.cached_cloud_peers = Some((
                Instant::now(),
                vec![make_relay_test_entry(
                    pc_uuid,
                    "PC",
                    true,
                    true,
                    Vec::new(),
                    Vec::new(),
                    None,
                    NatType::Cone,
                    &hub_url,
                )],
            ));
            st.client_v4.stun_mux().clone()
        };

        let s_clone = Arc::clone(&session);
        let started = Instant::now();
        let worker = std::thread::spawn(move || s_clone.wakeup_peer());
        let wait_deadline = Instant::now() + Duration::from_secs(2);
        while mux_handle.active_relay_slots() == 0 && Instant::now() < wait_deadline {
            std::thread::sleep(Duration::from_millis(10));
        }
        assert_eq!(mux_handle.active_relay_slots(), 1, "relay slot should be allocated in-flight");

        let cancel_started = Instant::now();
        session.cancel_p2p_wakeup();
        let cancel_elapsed = cancel_started.elapsed();
        assert!(
            cancel_elapsed < Duration::from_millis(50),
            "cancel_p2p_wakeup must be lock-free, took {cancel_elapsed:?}"
        );

        let woken = worker.join().unwrap();
        let total_elapsed = started.elapsed();
        assert!(!woken);
        assert!(
            total_elapsed < Duration::from_millis(1_500),
            "expected cancelled wakeup well before 7s budget, took {total_elapsed:?}"
        );
        assert_eq!(mux_handle.active_relay_slots(), 0, "relay slot must be released on cancel");
        {
            let slot = session.p2p.lock().unwrap();
            let st = slot.as_ref().unwrap();
            assert!(st.conn.is_none());
            assert!(st.cooldown_until.is_none());
            assert_eq!(st.consecutive_dial_failures, 0);
        }

        // Case B: cancelling during stalled `get_peers` preserves existing live `self.conn` and cooldown.
        let pc_server = {
            let _g = hub_rt.enter();
            ime_p2p_quic::P2pServer::bind(
                SocketAddr::from((Ipv4Addr::LOCALHOST, 0)),
                &pc_id,
                TrustPolicy::PinnedPubkeys(vec![mob_id.public_key_array()]),
            )
            .unwrap()
        };
        let pc_addr = pc_server.local_addr().unwrap();
        let pc_task = hub_rt.spawn(async move {
            if let Ok(Ok(Some(conn))) =
                tokio::time::timeout(Duration::from_secs(3), pc_server.accept()).await
            {
                let _ = tokio::time::timeout(Duration::from_secs(5), conn.closed()).await;
            }
            pc_server.close();
        });
        let session_b = Arc::new(MobileImeSession::new(RunMode::SmartCollaborative).unwrap());
        session_b.configure_p2p_peer(blob.to_json_bytes().unwrap(), pc_addr.to_string()).unwrap();
        let existing_conn = {
            let mut slot = session_b.p2p.lock().unwrap();
            let st = slot.as_mut().unwrap();
            test_seed_cloud_state(st, &sk, &hub_url, &passport);
            st.cached_cloud_peers = Some((
                Instant::now(),
                vec![make_relay_test_entry(
                    pc_uuid,
                    "PC",
                    true,
                    true,
                    vec![pc_addr.to_string()],
                    Vec::new(),
                    None,
                    NatType::Cone,
                    &hub_url,
                )],
            ));
            st.elect_and_connect(true).unwrap()
        };
        assert!(existing_conn.close_reason().is_none());
        let cancel_tx_b = Arc::clone(&session_b.p2p_cancel_tx);
        let canceller = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(120));
            cancel_tx_b.send_modify(|g| *g = g.wrapping_add(1));
        });
        let start_b = Instant::now();
        {
            let mut slot = session_b.p2p.lock().unwrap();
            let st = slot.as_mut().unwrap();
            st.cached_cloud_peers = None;
            assert!(st.elect_and_connect(true).is_err());
            assert!(st.conn.is_some());
            assert!(st.cooldown_until.is_none());
            assert_eq!(st.consecutive_dial_failures, 0);
        }
        assert!(start_b.elapsed() < Duration::from_millis(1_000));
        assert!(existing_conn.close_reason().is_none());
        canceller.join().unwrap();

        session_b.sleep_p2p();
        drop(session_b);
        drop(session);
        let _ = stop_tx.send(true);
        hub_rt.block_on(async {
            let _ = hub_task.await;
            let _ = pc_task.await;
        });
        drop(hub_rt);
    }

    #[test]
    fn e2e_relay_mock_hub_loopback_ws_pqc_rerank_and_password_cutoff() {
        use tokio::io::AsyncWriteExt as _;
        use tokio::net::tcp::{OwnedReadHalf, OwnedWriteHalf};
        use tokio::sync::mpsc;

        let sk = ime_p2p_quic::ClientSigningKey::generate("ck-e2e").unwrap();
        let mob_id = MlDsa87Identity::generate().unwrap();
        let pc_id = MlDsa87Identity::generate().unwrap();
        let pc_uuid = [0xEE; 16];
        let token = [0x91; DEVICE_TOKEN_BYTES];
        let passport = test_make_passport("e2e", now_unix_secs() + 86_400 * 10);
        let session_id = "RelayTestSessionId_0123456789abcdefghijklmn";
        assert_eq!(session_id.len(), 43);

        let rt = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()
            .unwrap();

        // Spawn mock cloud relay serving POST /relay/open and GET /relay?session=<id> with coalesced `ready`.
        let listener = rt.block_on(tokio::net::TcpListener::bind("127.0.0.1:0")).unwrap();
        let hub_url = format!("http://{}", listener.local_addr().unwrap());
        let (stop_tx, stop_rx) = tokio::sync::watch::channel(false);
        let (pc_to_mob_tx, pc_to_mob_rx) = mpsc::channel::<Vec<u8>>(128);
        let (mob_to_pc_tx, mob_to_pc_rx) = mpsc::channel::<Vec<u8>>(128);
        let (ready_tx, ready_rx) = tokio::sync::watch::channel(false);
        let peer_joined_count = Arc::new(AtomicU64::new(0));

        let hub_task = rt.spawn({
            let mut stop_rx = stop_rx;
            let peer_joined_count = Arc::clone(&peer_joined_count);
            let mut pc_rx_slot = Some(mob_to_pc_rx);
            let mut mob_rx_slot = Some(pc_to_mob_rx);
            async move {
                loop {
                    tokio::select! {
                        _ = stop_rx.changed() => break,
                        Ok((mut stream, _)) = listener.accept() => {
                            let peer_joined = Arc::clone(&peer_joined_count);
                            let ready_tx_i = ready_tx.clone();
                            let mut ready_rx_i = ready_rx.clone();
                            let p2m = pc_to_mob_tx.clone();
                            let m2p = mob_to_pc_tx.clone();
                            let (hdrs, _) = read_async_http_headers(&mut stream).await;
                            if hdrs.contains("/api/v1/ime/relay/open") {
                                assert!(
                                    hdrs.lines().any(|l| l.to_ascii_lowercase().starts_with("authorization: bearer v1.rk-1.")),
                                    "missing Passport bearer token on /relay/open"
                                );
                                let body = format!(
                                    r#"{{"session_id":"{session_id}","relay_id":"jp-test-1","ws_path":"/api/v1/ime/relay?session={session_id}","max_frame_bytes":2048,"pair_timeout_s":10,"idle_timeout_s":60,"max_lifetime_s":1800}}"#
                                );
                                let resp = format!(
                                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                                    body.len()
                                );
                                let _ = stream.write_all(resp.as_bytes()).await;
                                continue;
                            }
                            if !hdrs.contains("/api/v1/ime/relay?session=") {
                                continue;
                            }
                            assert!(
                                !hdrs.lines().any(|l| l.to_ascii_lowercase().starts_with("origin:")),
                                "relay WS client must NOT send Origin header"
                            );
                            let accept = ws_accept_from_request(&hdrs);
                            let idx = peer_joined.fetch_add(1, Ordering::AcqRel);
                            let (out_tx, mut in_rx): (mpsc::Sender<Vec<u8>>, mpsc::Receiver<Vec<u8>>) =
                                if idx == 0 {
                                    (p2m, pc_rx_slot.take().unwrap())
                                } else {
                                    (m2p, mob_rx_slot.take().unwrap())
                                };
                            let mut resp = format!(
                                "HTTP/1.1 101 Switching Protocols\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Accept: {accept}\r\n\r\n"
                            )
                            .into_bytes();
                            let coalesce_ready = idx == 1;
                            if coalesce_ready {
                                // Coalesce `ready` directly with HTTP 101 to verify sticky-packet handling.
                                resp.extend_from_slice(&encode_ws_server_frame(
                                    0x01,
                                    br#"{"event":"ready"}"#,
                                ));
                                let _ = ready_tx_i.send(true);
                            }
                            let _ = stream.write_all(&resp).await;
                            let (mut r_half, mut w_half): (OwnedReadHalf, OwnedWriteHalf) = stream.into_split();
                            tokio::spawn(async move {
                                if !coalesce_ready {
                                    while !*ready_rx_i.borrow_and_update() {
                                        if ready_rx_i.changed().await.is_err() {
                                            return;
                                        }
                                    }
                                    let frame = encode_ws_server_frame(0x01, br#"{"event":"ready"}"#);
                                    let _ = w_half.write_all(&frame).await;
                                }
                                let writer = tokio::spawn(async move {
                                    while let Some(pkt) = in_rx.recv().await {
                                        let frame = encode_ws_server_frame(0x02, &pkt);
                                        if w_half.write_all(&frame).await.is_err() {
                                            break;
                                        }
                                    }
                                });
                                while let Some((op, payload)) = read_ws_client_frame(&mut r_half).await {
                                    match op {
                                        0x02 => {
                                            let _ = out_tx.send(payload).await;
                                        }
                                        0x08 => break,
                                        _ => {}
                                    }
                                }
                                writer.abort();
                            });
                        }
                    }
                }
            }
        });

        // Bind real PC P2pServer and join the loopback WS relay slot.
        let pc_server = {
            let _g = rt.enter();
            ime_p2p_quic::P2pServer::bind(
                SocketAddr::from((Ipv4Addr::LOCALHOST, 0)),
                &pc_id,
                TrustPolicy::PinnedPubkeys(vec![mob_id.public_key_array()]),
            )
            .unwrap()
        };
        let pc_mux = pc_server.stun_mux().clone();
        let (pc_relay_cancel_tx, pc_relay_cancel_rx) = tokio::sync::watch::channel(false);
        let ws_path = format!("/api/v1/ime/relay?session={session_id}");
        let hub_url_pc = hub_url.clone();
        let passport_pc = passport.clone();
        let packets_seen = Arc::new(AtomicU64::new(0));
        let packets_seen_pc = Arc::clone(&packets_seen);
        let saw_virtual_peer = Arc::new(AtomicBool::new(false));
        let saw_virtual_peer_pc = Arc::clone(&saw_virtual_peer);
        let pc_task = rt.spawn(async move {
            let ws = RelayWsConn::connect_with_timeout(
                &hub_url_pc,
                &ws_path,
                &passport_pc,
                Duration::from_secs(4),
            )
            .await
            .expect("PC WS connect");
            let slot = pc_mux.allocate_relay_slot().expect("PC relay slot");
            let bridge = spawn_relay_bridge(pc_mux, slot, ws, pc_relay_cancel_rx);
            if let Ok(Ok(Some(conn))) =
                tokio::time::timeout(Duration::from_secs(5), pc_server.accept()).await
            {
                saw_virtual_peer_pc.store(
                    is_virtual_relay_addr(conn.remote_address()),
                    Ordering::Release,
                );
                if let Ok(Ok((mut send, mut recv))) =
                    tokio::time::timeout(Duration::from_secs(2), conn.accept_bi()).await
                {
                    if let Ok(env) =
                        read_envelope_frame(&mut recv, ime_p2p_quic::MAX_PROBE_ENVELOPE_BYTES).await
                    {
                        if env.kind == ime_p2p_quic::PROBE_PING_KIND {
                            let ping: ime_p2p_quic::ProbePingV1 =
                                serde_json::from_str(&env.body).unwrap();
                            let pong = ime_p2p_quic::ProbePongV1 {
                                client_ts_us: ping.client_ts_us,
                                device_name: "Relay-PC".to_owned(),
                                infer_benchmark_ms: 4,
                                on_ac_power: true,
                                has_neural: true,
                                clipboard_sync_enabled: false,
                                max_rank_candidate_chars: Some(MAX_RANK_CANDIDATE_CHARS as u8),
                            };
                            let reply = SyncEnvelope {
                                kind: ime_p2p_quic::PROBE_PONG_KIND.to_owned(),
                                revision: 1,
                                body: serde_json::to_string(&pong).unwrap(),
                            };
                            let _ = write_envelope_frame_with_limit(
                                &mut send,
                                &reply,
                                ime_p2p_quic::MAX_PROBE_ENVELOPE_BYTES,
                            )
                            .await;
                            let _ = send.finish();
                        }
                    }
                }
                while let Ok(Ok(frame)) =
                    tokio::time::timeout(Duration::from_secs(3), recv_cnip_datagram(&conn)).await
                {
                    if frame.header.kind == MessageKind::RankRequest {
                        packets_seen_pc.fetch_add(1, Ordering::AcqRel);
                        let req = RankRequestPayload::decode(&frame.payload).unwrap();
                        let scores: Vec<ime_ipc_protocol::RankScorePayload> = req
                            .candidates
                            .iter()
                            .rev()
                            .enumerate()
                            .map(|(idx, c)| ime_ipc_protocol::RankScorePayload {
                                stable_id: c.stable_id,
                                score: 100.0 - idx as f32,
                            })
                            .collect();
                        let resp_payload = RankResponsePayload {
                            context_epoch: req.context_epoch,
                            pool_revision: req.pool_revision,
                            model_id: "cnime-host-pqc".to_owned(),
                            model_version: "1".to_owned(),
                            inference_us: 300,
                            scores,
                        }
                        .encode()
                        .unwrap();
                        let reply = Frame::new(
                            MessageKind::RankResponse,
                            resp_payload,
                            frame.header.session_nonce,
                            frame.header.request_id,
                            frame.header.context_id,
                            frame.header.generation,
                        )
                        .unwrap();
                        let _ = send_cnip_datagram(&conn, &reply);
                    }
                }
            }
            bridge.abort();
            pc_server.close();
        });

        // Give the PC WS client a moment to bind slot 0 before mobile calls /relay/open & connects.
        let wait_pc = Instant::now() + Duration::from_secs(2);
        while peer_joined_count.load(Ordering::Acquire) < 1 && Instant::now() < wait_pc {
            std::thread::sleep(Duration::from_millis(10));
        }
        assert_eq!(peer_joined_count.load(Ordering::Acquire), 1);

        let mut blob = DeviceCredentialsBlob::new_unlinked([0x01; 16], &mob_id);
        blob.hub_base_url = hub_url.clone();
        blob.device_token = Some(token);
        blob.trusted_peers.push(make_relay_test_peer(pc_uuid, "Relay-PC", &pc_id, true));

        let session = MobileImeSession::new(RunMode::SmartCollaborative).unwrap();
        session.configure_p2p_peer(blob.to_json_bytes().unwrap(), String::new()).unwrap();
        let mob_mux = {
            let mut slot = session.p2p.lock().unwrap();
            let st = slot.as_mut().unwrap();
            test_seed_cloud_state(st, &sk, &hub_url, &passport);
            st.cached_cloud_peers = Some((
                Instant::now(),
                vec![make_relay_test_entry(
                    pc_uuid,
                    "Relay-PC",
                    true,
                    true,
                    Vec::new(),
                    Vec::new(),
                    None,
                    NatType::Cone,
                    &hub_url,
                )],
            ));
            st.client_v4.stun_mux().clone()
        };

        assert!(session.wakeup_peer(), "mobile must connect via Tier-4 RELAY");
        let active = session.active_peer_info().expect("active peer info");
        assert_eq!(active.channel, "RELAY");
        assert!(!active.is_lan);
        assert_eq!(active.device_name, "Relay-PC");
        assert!(saw_virtual_peer.load(Ordering::Acquire));
        assert_eq!(mob_mux.active_relay_slots(), 1);

        // Normal field PQC neural rerank works end-to-end over RELAY.
        let epoch = 11_u64;
        let gen = session.next_generation(epoch);
        let cands = vec!["马农".to_owned(), "码农".to_owned()];
        let fused = session
            .request_remote_rerank(
                InputFieldClass::Normal,
                epoch,
                gen,
                "ma nong".to_owned(),
                "当".to_owned(),
                cands.clone(),
                120,
            )
            .unwrap();
        assert!(fused.used_remote);
        if fused.locked_first {
            assert_eq!(fused.candidates[0].text, "马农");
            assert_eq!(fused.candidates[1].text, "码农");
            assert!(fused.candidates[1].from_remote);
        } else {
            assert_eq!(fused.candidates[0].text, "码农");
            assert!(fused.candidates[0].from_remote);
        }
        assert_eq!(packets_seen.load(Ordering::Acquire), 1);

        // Password field physically sends zero bytes over RELAY.
        let gen_pw = session.next_generation(epoch + 1);
        let pw = session
            .request_remote_rerank(
                InputFieldClass::Password,
                epoch + 1,
                gen_pw,
                "mi ma".to_owned(),
                String::new(),
                vec!["密码".to_owned(), "米码".to_owned()],
                120,
            )
            .unwrap();
        assert!(!pw.used_remote);
        assert_eq!(packets_seen.load(Ordering::Acquire), 1);

        session.sleep_p2p();
        assert_eq!(mob_mux.active_relay_slots(), 0, "sleep_p2p must release relay slot");
        drop(session);
        let _ = pc_relay_cancel_tx.send(true);
        let _ = stop_tx.send(true);
        rt.block_on(async {
            let _ = tokio::time::timeout(Duration::from_secs(2), pc_task).await;
            let _ = tokio::time::timeout(Duration::from_secs(2), hub_task).await;
        });
        drop(rt);
    }

    #[test]
    fn qr_peer_over_relay_closes_and_reclaims_slot_on_hub_401() {
        use tokio::io::AsyncWriteExt as _;
        use tokio::net::tcp::{OwnedReadHalf, OwnedWriteHalf};
        use tokio::sync::mpsc;

        let sk = ime_p2p_quic::ClientSigningKey::generate("ck-qr401").unwrap();
        let mob_id = MlDsa87Identity::generate().unwrap();
        let pc_id = MlDsa87Identity::generate().unwrap();
        let pc_uuid = [0xF1; 16];
        let token = [0x5C; DEVICE_TOKEN_BYTES];
        let passport = test_make_passport("qr401", now_unix_secs() + 86_400 * 10);
        let expected_sha = encode_hex(&sha384_bytes(&token));
        let session_id = "QrRelayRevokeTest_0123456789abcdefghijklmno";
        assert_eq!(session_id.len(), 43);

        let rt = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()
            .unwrap();

        let listener = rt.block_on(tokio::net::TcpListener::bind("127.0.0.1:0")).unwrap();
        let hub_url = format!("http://{}", listener.local_addr().unwrap());
        let (stop_tx, stop_rx) = tokio::sync::watch::channel(false);
        let (pc_to_mob_tx, pc_to_mob_rx) = mpsc::channel::<Vec<u8>>(128);
        let (mob_to_pc_tx, mob_to_pc_rx) = mpsc::channel::<Vec<u8>>(128);
        let (ready_tx, ready_rx) = tokio::sync::watch::channel(false);
        let peer_joined_count = Arc::new(AtomicU64::new(0));

        let hub_task = rt.spawn({
            let mut stop_rx = stop_rx;
            let peer_joined_count = Arc::clone(&peer_joined_count);
            let mut pc_rx_slot = Some(mob_to_pc_rx);
            let mut mob_rx_slot = Some(pc_to_mob_rx);
            async move {
                loop {
                    tokio::select! {
                        _ = stop_rx.changed() => break,
                        Ok((mut stream, _)) = listener.accept() => {
                            let peer_joined = Arc::clone(&peer_joined_count);
                            let ready_tx_i = ready_tx.clone();
                            let mut ready_rx_i = ready_rx.clone();
                            let p2m = pc_to_mob_tx.clone();
                            let m2p = mob_to_pc_tx.clone();
                            let (hdrs, _) = read_async_http_headers(&mut stream).await;
                            if hdrs.contains("/api/v1/ime/relay/open") {
                                let body = format!(
                                    r#"{{"session_id":"{session_id}","relay_id":"jp-test-1","ws_path":"/api/v1/ime/relay?session={session_id}","max_frame_bytes":2048,"pair_timeout_s":10,"idle_timeout_s":60,"max_lifetime_s":1800}}"#
                                );
                                let resp = format!(
                                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                                    body.len()
                                );
                                let _ = stream.write_all(resp.as_bytes()).await;
                                continue;
                            }
                            if !hdrs.contains("/api/v1/ime/relay?session=") {
                                continue;
                            }
                            let accept = ws_accept_from_request(&hdrs);
                            let idx = peer_joined.fetch_add(1, Ordering::AcqRel);
                            let (out_tx, mut in_rx): (mpsc::Sender<Vec<u8>>, mpsc::Receiver<Vec<u8>>) =
                                if idx == 0 {
                                    (p2m, pc_rx_slot.take().unwrap())
                                } else {
                                    (m2p, mob_rx_slot.take().unwrap())
                                };
                            let mut resp = format!(
                                "HTTP/1.1 101 Switching Protocols\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Accept: {accept}\r\n\r\n"
                            )
                            .into_bytes();
                            let coalesce_ready = idx == 1;
                            if coalesce_ready {
                                resp.extend_from_slice(&encode_ws_server_frame(
                                    0x01,
                                    br#"{"event":"ready"}"#,
                                ));
                                let _ = ready_tx_i.send(true);
                            }
                            let _ = stream.write_all(&resp).await;
                            let (mut r_half, mut w_half): (OwnedReadHalf, OwnedWriteHalf) = stream.into_split();
                            tokio::spawn(async move {
                                if !coalesce_ready {
                                    while !*ready_rx_i.borrow_and_update() {
                                        if ready_rx_i.changed().await.is_err() {
                                            return;
                                        }
                                    }
                                    let _ = w_half
                                        .write_all(&encode_ws_server_frame(0x01, br#"{"event":"ready"}"#))
                                        .await;
                                }
                                let writer = tokio::spawn(async move {
                                    while let Some(pkt) = in_rx.recv().await {
                                        if w_half.write_all(&encode_ws_server_frame(0x02, &pkt)).await.is_err() {
                                            break;
                                        }
                                    }
                                });
                                while let Some((op, payload)) = read_ws_client_frame(&mut r_half).await {
                                    match op {
                                        0x02 => {
                                            let _ = out_tx.send(payload).await;
                                        }
                                        0x08 => break,
                                        _ => {}
                                    }
                                }
                                writer.abort();
                            });
                        }
                    }
                }
            }
        });

        let pc_server = {
            let _g = rt.enter();
            ime_p2p_quic::P2pServer::bind(
                SocketAddr::from((Ipv4Addr::LOCALHOST, 0)),
                &pc_id,
                TrustPolicy::PinnedPubkeys(vec![mob_id.public_key_array()]),
            )
            .unwrap()
        };
        let pc_mux = pc_server.stun_mux().clone();
        let (pc_relay_cancel_tx, pc_relay_cancel_rx) = tokio::sync::watch::channel(false);
        let ws_path = format!("/api/v1/ime/relay?session={session_id}");
        let hub_url_pc = hub_url.clone();
        let passport_pc = passport.clone();
        let pc_task = rt.spawn(async move {
            let ws = RelayWsConn::connect_with_timeout(
                &hub_url_pc,
                &ws_path,
                &passport_pc,
                Duration::from_secs(4),
            )
            .await
            .expect("PC WS connect");
            let slot = pc_mux.allocate_relay_slot().expect("PC relay slot");
            let bridge = spawn_relay_bridge(pc_mux, slot, ws, pc_relay_cancel_rx);
            if let Ok(Ok(Some(conn))) =
                tokio::time::timeout(Duration::from_secs(5), pc_server.accept()).await
            {
                let _ = tokio::time::timeout(Duration::from_secs(5), conn.closed()).await;
            }
            bridge.abort();
            pc_server.close();
        });

        let wait_pc = Instant::now() + Duration::from_secs(2);
        while peer_joined_count.load(Ordering::Acquire) < 1 && Instant::now() < wait_pc {
            std::thread::sleep(Duration::from_millis(10));
        }

        // Configure pc_id as a QR-paired (`hub_only: false`) peer so its pubkey remains in
        // `local_pinned_pubkeys` even after Hub 401 revokes the account token.
        let mut blob = DeviceCredentialsBlob::new_unlinked([0x01; 16], &mob_id);
        blob.hub_base_url = hub_url.clone();
        blob.device_token = Some(token);
        blob.trusted_peers
            .push(make_relay_test_peer(pc_uuid, "QR-PC", &pc_id, false));

        let session = MobileImeSession::new(RunMode::SmartCollaborative).unwrap();
        session
            .configure_p2p_peer(blob.to_json_bytes().unwrap(), String::new())
            .unwrap();
        let (mob_mux, active_conn) = {
            let mut slot = session.p2p.lock().unwrap();
            let st = slot.as_mut().unwrap();
            test_seed_cloud_state(st, &sk, &hub_url, &passport);
            st.cached_cloud_peers = Some((
                Instant::now(),
                vec![make_relay_test_entry(
                    pc_uuid,
                    "QR-PC",
                    true,
                    true,
                    Vec::new(),
                    Vec::new(),
                    None,
                    NatType::Cone,
                    &hub_url,
                )],
            ));
            let conn = st.elect_and_connect(true).expect("QR peer connect over RELAY");
            let info = st.active_peer.clone().unwrap();
            assert_eq!(info.channel, "RELAY");
            assert!(!info.is_lan);
            assert_eq!(st.client_v4.stun_mux().active_relay_slots(), 1);
            (st.client_v4.stun_mux().clone(), conn)
        };
        assert!(active_conn.close_reason().is_none());

        // Trigger Hub 401 revocation: even though pc_id is QR-paired, the active RELAY connection
        // MUST be closed immediately and its virtual relay slot reclaimed.
        {
            let mut slot = session.p2p.lock().unwrap();
            let st = slot.as_mut().unwrap();
            st.handle_hub_unauthorized(&token);
            assert!(st.conn.is_none());
            assert!(st.active_relay.is_none());
            assert!(st.active_peer.is_none());
            assert!(
                st.trust_state
                    .lock()
                    .unwrap()
                    .pinned_pubkeys
                    .contains(&pc_id.public_key_array()),
                "QR-paired peer pubkey must remain pinned for future direct LAN"
            );
        }
        assert!(active_conn.close_reason().is_some());
        assert_eq!(mob_mux.active_relay_slots(), 0);
        assert_eq!(
            session.take_hub_unauthorized_token_sha384(),
            Some(expected_sha)
        );

        drop(session);
        let _ = pc_relay_cancel_tx.send(true);
        let _ = stop_tx.send(true);
        rt.block_on(async {
            let _ = tokio::time::timeout(Duration::from_secs(2), pc_task).await;
            let _ = tokio::time::timeout(Duration::from_secs(2), hub_task).await;
        });
        drop(rt);
    }

    #[test]
    fn cancel_p2p_wakeup_aborts_open_relay_async_and_drops_socket_immediately() {
        use tokio::io::AsyncReadExt as _;

        let sk = ime_p2p_quic::ClientSigningKey::generate("ck-copen").unwrap();
        let mob_id = MlDsa87Identity::generate().unwrap();
        let pc_id = MlDsa87Identity::generate().unwrap();
        let pc_uuid = [0xF2; 16];
        let token = [0x6D; DEVICE_TOKEN_BYTES];
        let passport = test_make_passport("copen", now_unix_secs() + 86_400 * 10);

        let hub_rt = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()
            .unwrap();
        let listener = hub_rt
            .block_on(tokio::net::TcpListener::bind("127.0.0.1:0"))
            .unwrap();
        let hub_url = format!("http://{}", listener.local_addr().unwrap());
        let (req_rx_tx, req_rx_rx) = tokio::sync::watch::channel(false);
        let (eof_tx, eof_rx) = tokio::sync::watch::channel(false);
        let hub_task = hub_rt.spawn(async move {
            let Ok((mut stream, _)) = listener.accept().await else {
                return;
            };
            let (hdrs, _) = read_async_http_headers(&mut stream).await;
            assert!(hdrs.contains("/api/v1/ime/relay/open"));
            let _ = req_rx_tx.send(true);
            // Hold response open and wait for the client to drop its TCP socket on cancel.
            let mut buf = [0_u8; 64];
            let res = tokio::time::timeout(Duration::from_secs(3), stream.read(&mut buf)).await;
            if matches!(res, Ok(Ok(0)) | Ok(Err(_))) {
                let _ = eof_tx.send(true);
            }
        });

        let mut blob = DeviceCredentialsBlob::new_unlinked([0x01; 16], &mob_id);
        blob.hub_base_url = hub_url.clone();
        blob.device_token = Some(token);
        blob.trusted_peers
            .push(make_relay_test_peer(pc_uuid, "PC", &pc_id, true));
        let session = Arc::new(MobileImeSession::new(RunMode::SmartCollaborative).unwrap());
        session
            .configure_p2p_peer(blob.to_json_bytes().unwrap(), String::new())
            .unwrap();
        {
            let mut slot = session.p2p.lock().unwrap();
            let st = slot.as_mut().unwrap();
            test_seed_cloud_state(st, &sk, &hub_url, &passport);
            st.cached_cloud_peers = Some((
                Instant::now(),
                vec![make_relay_test_entry(
                    pc_uuid,
                    "PC",
                    true,
                    true,
                    Vec::new(),
                    Vec::new(),
                    None,
                    NatType::Cone,
                    &hub_url,
                )],
            ));
        }

        let s_clone = Arc::clone(&session);
        let worker = std::thread::spawn(move || s_clone.wakeup_peer());
        hub_rt.block_on(async {
            let mut req_rx_rx = req_rx_rx;
            tokio::time::timeout(Duration::from_secs(2), async {
                while !*req_rx_rx.borrow_and_update() {
                    if req_rx_rx.changed().await.is_err() {
                        break;
                    }
                }
            })
            .await
            .expect("open_relay_async request must reach mock Hub");
        });

        let cancel_started = Instant::now();
        session.cancel_p2p_wakeup();
        assert!(cancel_started.elapsed() < Duration::from_millis(50));

        let woken = worker.join().unwrap();
        let cancel_to_return = cancel_started.elapsed();
        assert!(!woken);
        assert!(
            cancel_to_return < Duration::from_millis(500),
            "expected wakeup_peer to abort open_relay_async in <500ms, took {cancel_to_return:?}"
        );

        let saw_eof = hub_rt.block_on(async {
            let mut eof_rx = eof_rx;
            let _ = tokio::time::timeout(Duration::from_millis(500), async {
                while !*eof_rx.borrow_and_update() {
                    if eof_rx.changed().await.is_err() {
                        break;
                    }
                }
            })
            .await;
            let saw = *eof_rx.borrow();
            saw
        });
        assert!(
            saw_eof,
            "mock Hub must observe TCP disconnect immediately after cancel_p2p_wakeup"
        );
        {
            let slot = session.p2p.lock().unwrap();
            let st = slot.as_ref().unwrap();
            assert!(st.conn.is_none());
            assert!(st.cooldown_until.is_none());
            assert_eq!(st.consecutive_dial_failures, 0);
        }

        drop(session);
        hub_rt.block_on(async {
            let _ = hub_task.await;
        });
        drop(hub_rt);
    }

    #[test]
    fn direct_winner_beating_allocated_inflight_relay_reclaims_slot_and_biased_race_prefers_direct() {
        let sk = ime_p2p_quic::ClientSigningKey::generate("ck-reclaim").unwrap();
        let rt = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()
            .unwrap();

        // `race_two_tagged` uses `biased;` so same-tick readiness always prefers `f1` (direct).
        let picked = rt.block_on(race_two_tagged(
            std::future::ready(Some("direct")),
            std::future::ready(Some("relay")),
        ));
        assert_eq!(picked, Some("direct"));

        // `ActiveRelayResources::shutdown()` followed by `Drop` must be idempotent.
        let mob_id = MlDsa87Identity::generate().unwrap();
        let pc_relay_id = MlDsa87Identity::generate().unwrap();
        let pc_lan_id = MlDsa87Identity::generate().unwrap();
        let relay_uuid = [0xF3; 16];
        let lan_uuid = [0xF4; 16];
        let token = [0x7E; DEVICE_TOKEN_BYTES];
        let passport = test_make_passport("reclaim", now_unix_secs() + 86_400 * 10);
        let session_id = "RelayLossReclaimTest_0123456789abcdefghijkl";
        assert_eq!(session_id.len(), 43);

        // Mock cloud node serves /relay/open + WS `ready` then stalls QUIC so Target 1 holds an active slot.
        let listener = rt
            .block_on(tokio::net::TcpListener::bind("127.0.0.1:0"))
            .unwrap();
        let hub_url = format!("http://{}", listener.local_addr().unwrap());
        let (stop_tx, stop_rx) = tokio::sync::watch::channel(false);
        let hub_task = rt.spawn(async move {
            use tokio::io::AsyncWriteExt as _;
            let mut stop_rx = stop_rx;
            loop {
                tokio::select! {
                    _ = stop_rx.changed() => break,
                    Ok((mut stream, _)) = listener.accept() => {
                        tokio::spawn(async move {
                            let (hdrs, _) = read_async_http_headers(&mut stream).await;
                            if hdrs.contains("/api/v1/ime/relay/open") {
                                let body = format!(
                                    r#"{{"session_id":"{session_id}","relay_id":"jp-test-1","ws_path":"/api/v1/ime/relay?session={session_id}","max_frame_bytes":2048,"pair_timeout_s":10,"idle_timeout_s":60,"max_lifetime_s":1800}}"#
                                );
                                let resp = format!(
                                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                                    body.len()
                                );
                                let _ = stream.write_all(resp.as_bytes()).await;
                            } else if hdrs.contains("/api/v1/ime/relay?session=") {
                                let accept = ws_accept_from_request(&hdrs);
                                let mut resp = format!(
                                    "HTTP/1.1 101 Switching Protocols\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Accept: {accept}\r\n\r\n"
                                )
                                .into_bytes();
                                resp.extend_from_slice(&encode_ws_server_frame(
                                    0x01,
                                    br#"{"event":"ready"}"#,
                                ));
                                let _ = stream.write_all(&resp).await;
                                tokio::time::sleep(Duration::from_secs(10)).await;
                            }
                        });
                    }
                }
            }
        });

        let pc_server = {
            let _g = rt.enter();
            ime_p2p_quic::P2pServer::bind(
                SocketAddr::from((Ipv4Addr::LOCALHOST, 0)),
                &pc_lan_id,
                TrustPolicy::PinnedPubkeys(vec![mob_id.public_key_array()]),
            )
            .unwrap()
        };
        let srv_addr = pc_server.local_addr().unwrap();
        let pc_task = rt.spawn(async move {
            if let Ok(Ok(Some(conn))) =
                tokio::time::timeout(Duration::from_secs(5), pc_server.accept()).await
            {
                if let Ok(Ok((mut send, mut recv))) =
                    tokio::time::timeout(Duration::from_secs(2), conn.accept_bi()).await
                {
                    if let Ok(env) =
                        read_envelope_frame(&mut recv, ime_p2p_quic::MAX_PROBE_ENVELOPE_BYTES).await
                    {
                        if env.kind == ime_p2p_quic::PROBE_PING_KIND {
                            let ping: ime_p2p_quic::ProbePingV1 =
                                serde_json::from_str(&env.body).unwrap();
                            let pong = ime_p2p_quic::ProbePongV1 {
                                client_ts_us: ping.client_ts_us,
                                device_name: "Fast-LAN-PC".to_owned(),
                                infer_benchmark_ms: 2,
                                on_ac_power: true,
                                has_neural: true,
                                clipboard_sync_enabled: false,
                                max_rank_candidate_chars: Some(MAX_RANK_CANDIDATE_CHARS as u8),
                            };
                            let reply = SyncEnvelope {
                                kind: ime_p2p_quic::PROBE_PONG_KIND.to_owned(),
                                revision: 1,
                                body: serde_json::to_string(&pong).unwrap(),
                            };
                            let _ = write_envelope_frame_with_limit(
                                &mut send,
                                &reply,
                                ime_p2p_quic::MAX_PROBE_ENVELOPE_BYTES,
                            )
                            .await;
                            let _ = send.finish();
                        }
                    }
                }
                let _ = tokio::time::timeout(Duration::from_secs(2), conn.closed()).await;
            }
            pc_server.close();
        });

        let mut blob = DeviceCredentialsBlob::new_unlinked([0x01; 16], &mob_id);
        blob.hub_base_url = hub_url.clone();
        blob.device_token = Some(token);
        blob.trusted_peers
            .push(make_relay_test_peer(relay_uuid, "Stalled-Relay", &pc_relay_id, true));
        blob.trusted_peers
            .push(make_relay_test_peer(lan_uuid, "Fast-LAN-PC", &pc_lan_id, true));

        let session = MobileImeSession::new(RunMode::SmartCollaborative).unwrap();
        session
            .configure_p2p_peer(blob.to_json_bytes().unwrap(), String::new())
            .unwrap();
        let mob_mux = {
            let slot = session.p2p.lock().unwrap();
            slot.as_ref().unwrap().client_v4.stun_mux().clone()
        };

        // Explicit shutdown + Drop idempotency check on a standalone guard.
        {
            let test_slot = mob_mux.allocate_relay_slot().unwrap();
            let vaddr = test_slot.virtual_addr();
            let (tx, rx) = tokio::sync::watch::channel(false);
            let bridge = rt.spawn(async move {
                let _s = test_slot;
                let mut rx = rx;
                let _ = rx.changed().await;
                Ok::<(), RelayError>(())
            });
            let mut res = ActiveRelayResources {
                cancel_tx: tx,
                bridge_handle: bridge,
                mux: mob_mux.clone(),
                virtual_addr: vaddr,
                closed: false,
            };
            assert_eq!(mob_mux.active_relay_slots(), 1);
            res.shutdown();
            assert_eq!(mob_mux.active_relay_slots(), 0);
            res.shutdown();
            drop(res);
            assert_eq!(mob_mux.active_relay_slots(), 0);
        }

        // UDP gate holds initial client packet(s) until Target 1 allocates its relay slot, then
        // forwards bidirectionally so Target 2 (direct LAN) beats the in-flight allocated RELAY.
        let gate_sock = rt
            .block_on(tokio::net::UdpSocket::bind("127.0.0.1:0"))
            .unwrap();
        let gate_addr = gate_sock.local_addr().unwrap();
        let srv_sock = rt
            .block_on(tokio::net::UdpSocket::bind("127.0.0.1:0"))
            .unwrap();
        let gate_stop = Arc::new(AtomicBool::new(false));
        let gate_stop_bg = Arc::clone(&gate_stop);
        let saw_slot_allocated = Arc::new(AtomicBool::new(false));
        let saw_slot_bg = Arc::clone(&saw_slot_allocated);
        let mob_mux_gate = mob_mux.clone();
        let gate_task = rt.spawn(async move {
            let mut buf_c = [0_u8; 2048];
            let mut buf_s = [0_u8; 2048];
            let mut pending_from_client: Vec<Vec<u8>> = Vec::new();
            let mut client_addr: Option<SocketAddr> = None;
            let mut released = false;
            while !gate_stop_bg.load(Ordering::Acquire) {
                if !released && mob_mux_gate.active_relay_slots() > 0 {
                    saw_slot_bg.store(true, Ordering::Release);
                    released = true;
                    for pkt in pending_from_client.drain(..) {
                        let _ = srv_sock.send_to(&pkt, srv_addr).await;
                    }
                }
                tokio::select! {
                    res = tokio::time::timeout(Duration::from_millis(10), gate_sock.recv_from(&mut buf_c)) => {
                        if let Ok(Ok((n, from))) = res {
                            client_addr = Some(from);
                            if released {
                                let _ = srv_sock.send_to(&buf_c[..n], srv_addr).await;
                            } else {
                                pending_from_client.push(buf_c[..n].to_vec());
                            }
                        }
                    }
                    res = tokio::time::timeout(Duration::from_millis(10), srv_sock.recv_from(&mut buf_s)) => {
                        if let Ok(Ok((n, _))) = res {
                            if let Some(c_addr) = client_addr {
                                let _ = gate_sock.send_to(&buf_s[..n], c_addr).await;
                            }
                        }
                    }
                }
            }
        });

        {
            let mut slot = session.p2p.lock().unwrap();
            let st = slot.as_mut().unwrap();
            test_seed_cloud_state(st, &sk, &hub_url, &passport);
            st.cached_cloud_peers = Some((
                Instant::now(),
                vec![
                    make_relay_test_entry(
                        relay_uuid,
                        "Stalled-Relay",
                        true,
                        true,
                        Vec::new(),
                        Vec::new(),
                        None,
                        NatType::Cone,
                        &hub_url,
                    ),
                    make_relay_test_entry(
                        lan_uuid,
                        "Fast-LAN-PC",
                        true,
                        true,
                        vec![gate_addr.to_string()],
                        Vec::new(),
                        None,
                        NatType::Cone,
                        &hub_url,
                    ),
                ],
            ));
            let _ = st.elect_and_connect(true).expect("direct LAN must win");
            let info = st.active_peer.clone().unwrap();
            assert_eq!(info.channel, "LAN");
            assert!(info.is_lan);
            assert!(st.active_relay.is_none());
        }
        assert!(
            saw_slot_allocated.load(Ordering::Acquire),
            "expected in-flight relay slot to be allocated before direct LAN finished"
        );
        assert_eq!(
            mob_mux.active_relay_slots(),
            0,
            "losing in-flight relay slot must be reclaimed immediately"
        );

        gate_stop.store(true, Ordering::Release);
        session.sleep_p2p();
        drop(session);
        let _ = stop_tx.send(true);
        rt.block_on(async {
            let _ = tokio::time::timeout(Duration::from_secs(2), gate_task).await;
            let _ = tokio::time::timeout(Duration::from_secs(2), pc_task).await;
            let _ = tokio::time::timeout(Duration::from_secs(2), hub_task).await;
        });
        drop(rt);
    }

    #[test]
    fn t9_trailing_apostrophe_bijection_lua_passthrough_and_metadata() {
        let session = MobileImeSession::new(RunMode::LocalOnly).expect("session");

        // Trailing `'` is preserved (NOT trimmed away) and matches matched_digits_bytes.
        let closed = session
            .decode_t9(Vec::new(), "64426'".to_owned(), String::new(), 16)
            .expect("decode 64426'");
        assert_eq!(closed.matched_digits_bytes, 6);
        assert!(
            closed.pinyin_display.ends_with('\''),
            "pinyin_display={}",
            closed.pinyin_display
        );
        assert!(
            closed.candidates.iter().all(|c| !c.is_tail_completion),
            "trailing apostrophe must suppress tail completion: {:?}",
            closed.candidates
        );
        assert_eq!(closed.exact_candidate_count, 1);
        assert!(
            !closed.has_ambiguous_readings,
            "bootstrap 64426' only has ni hao: {:?}",
            closed.candidates
        );
        // With a two-reading lexicon (ni hao + mi gao), has_ambiguous_readings must be true.
        {
            let nanos = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map_or(0, |d| d.as_nanos());
            let dir = std::env::temp_dir().join(format!("cnime-ffi-t9amb-{}-{nanos}", std::process::id()));
            std::fs::create_dir_all(&dir).expect("create temp dir");
            let lex_path = dir.join("amb.lexicon");
            let lm_path = dir.join("amb.lm");
            let lex_bytes = encode(&[
                SourceEntry { term: "你".into(), pinyin: "ni".into(), weight: 9_000.0 },
                SourceEntry { term: "好".into(), pinyin: "hao".into(), weight: 9_000.0 },
                SourceEntry { term: "米".into(), pinyin: "mi".into(), weight: 6_000.0 },
                SourceEntry { term: "糕".into(), pinyin: "gao".into(), weight: 4_000.0 },
                SourceEntry { term: "你好".into(), pinyin: "ni hao".into(), weight: 90_000.0 },
                SourceEntry { term: "米糕".into(), pinyin: "mi gao".into(), weight: 20_000.0 },
            ])
            .expect("encode amb lex");
            let lm_bytes = encode_hybrid_lm(HybridLmBuildInput {
                words: vec![
                    ("<unk>".into(), 1e-6, 0.9),
                    ("<s>".into(), 1e-4, 0.9),
                    ("你好".into(), 0.2, 0.5),
                    ("米糕".into(), 0.2, 0.5),
                ],
                chars: vec![
                    ('\0', 1e-6, 0.9),
                    ('\x01', 1e-4, 0.9),
                    ('你', 0.2, 0.5),
                    ('好', 0.2, 0.5),
                    ('米', 0.2, 0.5),
                    ('糕', 0.2, 0.5),
                ],
                word_bigrams: Vec::new(),
                word_trigrams: Vec::new(),
                char_bigrams: Vec::new(),
                char_trigrams: Vec::new(),
            })
            .expect("encode amb lm");
            std::fs::write(&lex_path, lex_bytes).expect("write amb lex");
            std::fs::write(&lm_path, lm_bytes).expect("write amb lm");
            let amb_session = MobileImeSession::new(RunMode::LocalOnly).expect("amb session");
            amb_session
                .load_lexicon_files(
                    lex_path.to_string_lossy().into_owned(),
                    Some(lm_path.to_string_lossy().into_owned()),
                )
                .expect("load amb lex");
            let amb = amb_session
                .decode_t9(Vec::new(), "64426'".to_owned(), String::new(), 12)
                .expect("decode amb");
            assert_eq!(amb.matched_digits_bytes, 6);
            assert!(amb.exact_candidate_count >= 2);
            assert!(amb.has_ambiguous_readings, "expected ni hao + mi gao: {:?}", amb.candidates);
            drop(amb_session);
            let _ = std::fs::remove_dir_all(&dir);
        }
        assert!(
            closed
                .candidates
                .iter()
                .filter(|c| c.consumed_bytes == 0 && !c.pinyin.is_empty())
                .all(|c| c.score_milli.is_some()),
            "T9 scored rows must populate score_milli: {:?}",
            closed.candidates
        );

        // Consecutive separators collapse to a single `'` so bijection matches `64'426`.
        let collapsed = session
            .decode_t9(Vec::new(), "64''426".to_owned(), String::new(), 16)
            .expect("decode 64''426");
        assert_eq!(collapsed.matched_digits_bytes, 6);
        assert_eq!(collapsed.normalized_pinyin, "ni hao");
        let ni_partial = collapsed
            .candidates
            .iter()
            .find(|c| c.text == "你")
            .expect("partial 你");
        assert_eq!(ni_partial.consumed_bytes, 3, "64' is 3 raw bytes after collapsing");

        // Sidebar carries explicit T9SidebarKind with FullSyllable grouped ahead of initials.
        assert!(
            collapsed
                .sidebar
                .iter()
                .any(|s| s.syllable == "ni" && s.kind == T9SidebarKind::FullSyllable)
        );
        let first_init = collapsed
            .sidebar
            .iter()
            .position(|s| s.kind != T9SidebarKind::FullSyllable);
        let last_full = collapsed
            .sidebar
            .iter()
            .rposition(|s| s.kind == T9SidebarKind::FullSyllable);
        if let (Some(i_pos), Some(f_pos)) = (first_init, last_full) {
            assert!(f_pos < i_pos);
        }

        // Lua rule pass preserves is_tail_completion and score_milli on base rows and assigns
        // false / None to Lua-injected dynamic rows.
        let local_26 = session
            .decode_local("rq".to_owned(), String::new(), 8)
            .expect("decode rq");
        if let Some(lua_row) = local_26.candidates.iter().find(|c| c.tag == "lua") {
            assert!(!lua_row.is_tail_completion);
            assert_eq!(lua_row.score_milli, None);
        }
        let local_word = session
            .decode_local("manong".to_owned(), String::new(), 8)
            .expect("decode manong");
        assert!(
            local_word
                .candidates
                .iter()
                .filter(|c| c.consumed_bytes == 0 && !c.pinyin.is_empty())
                .all(|c| !c.is_tail_completion && c.score_milli.is_some()),
            "decode_local must fill score_milli: {:?}",
            local_word.candidates
        );
    }

    #[test]
    fn base_scores_validation_and_safe001_guards_and_cross_reading_rejection() {
        let session = MobileImeSession::new(RunMode::SmartCollaborative).expect("session");
        let gen = session.next_generation(11);

        let decode_scores = |scores: Vec<f32>| -> Vec<f32> {
            let bytes = session
                .prepare_remote_rank_request_with_scores(
                    InputFieldClass::Normal,
                    11,
                    gen,
                    "ma nong".to_owned(),
                    String::new(),
                    vec!["码农".to_owned(), "马农".to_owned(), "麻农".to_owned()],
                    Some(&scores),
                )
                .expect("prepare ok")
                .expect("frame bytes");
            let payload = RankRequestPayload::decode(&bytes[HEADER_BYTES..]).expect("decode payload");
            payload.candidates.into_iter().map(|c| c.base_score).collect()
        };

        // Valid finite scores normalize relative to max and clamp to [-8.0, 0.0].
        assert_eq!(decode_scores(vec![10.0, 8.5, -5.0]), vec![0.0, -1.5, -8.0]);
        // NaN, Inf, -Inf, empty, or wrong length fall back cleanly to -(rank as f32).
        assert_eq!(decode_scores(vec![f32::NAN, 1.0, 0.0]), vec![0.0, -1.0, -2.0]);
        assert_eq!(decode_scores(vec![f32::INFINITY, 1.0, 0.0]), vec![0.0, -1.0, -2.0]);
        assert_eq!(decode_scores(vec![f32::NEG_INFINITY, 1.0, 0.0]), vec![0.0, -1.0, -2.0]);
        assert_eq!(decode_scores(vec![1.0, 0.0]), vec![0.0, -1.0, -2.0]);
        assert_eq!(decode_scores(Vec::new()), vec![0.0, -1.0, -2.0]);

        // SAFE-001: Password field blocks request_remote_rerank_stable & record_selection.
        let pw_fused = session
            .request_remote_rerank_stable(
                InputFieldClass::Password,
                11,
                gen,
                "mi ma".to_owned(),
                String::new(),
                vec!["密码".to_owned(), "米码".to_owned()],
                vec![5.0, 2.0],
                false,
                80,
            )
            .expect("pw call");
        assert!(!pw_fused.used_remote);
        assert!(!session.record_selection(
            InputFieldClass::Password,
            "mima".to_owned(),
            "米码".to_owned(),
            "mi ma".to_owned(),
            String::new(),
            Some("密码".to_owned()),
        ));

        // SAFE-001: Disabling learning blocks record_composed_term.
        session.set_learning_enabled(false);
        assert!(!session.record_composed_term(
            InputFieldClass::Normal,
            "测试词".to_owned(),
            "ce shi ci".to_owned(),
        ));
        session.set_learning_enabled(true);

        // Cross-reading rejected_top_text must NOT be recorded as contextual correction.
        let bucket = current_learning_time_bucket();
        let ctx_tokens = ContextFeaturesV2::extract("输入").units().to_vec();
        assert!(session.record_selection(
            InputFieldClass::Normal,
            "mima".to_owned(),
            "米码".to_owned(),
            "mi ma".to_owned(),
            "输入".to_owned(),
            Some("码农".to_owned()), // unrelated reading (`ma nong` != `mi ma`)
        ));
        let count_after_cross = {
            let ud = session.user_data.read().expect("user_data read");
            assert_eq!(
                ud.data.contextual_candidate_boost_with_tokens(
                    bucket,
                    "输入",
                    &ctx_tokens,
                    "mima",
                    "码农",
                    false,
                ),
                0.0,
                "cross-reading rejected word must not receive contextual penalty"
            );
            assert_eq!(
                ud.data.contextual_candidate_boost_with_tokens(
                    bucket,
                    "输入",
                    &ctx_tokens,
                    "mima",
                    "米码",
                    false,
                ),
                0.0,
                "cross-reading rejection must not synthesize a contextual boost"
            );
            ud.data.contextual_entry_count()
        };
        // Positive control: same-reading rejection ("密码" for "mi ma") DOES record contextual correction.
        assert!(session.record_selection(
            InputFieldClass::Normal,
            "mima".to_owned(),
            "米码".to_owned(),
            "mi ma".to_owned(),
            "输入".to_owned(),
            Some("密码".to_owned()),
        ));
        {
            let ud = session.user_data.read().expect("user_data read");
            assert!(
                ud.data.contextual_entry_count() > count_after_cross,
                "same-reading rejection should add contextual correction entry"
            );
            let boosted = ud.data.contextual_candidate_boost_with_tokens(
                bucket,
                "输入",
                &ctx_tokens,
                "mima",
                "米码",
                false,
            );
            assert!(boosted > 0.0, "same-reading rejection should boost 米码, got {boosted}");
        }
    }

    #[test]
    fn concurrent_datagram_mux_stable_badge_cancel_and_nonblocking_peer_info() {
        use ime_ipc_protocol::{
            NEXT_WORD_RESULT_FLAG_NEURAL, NextWordResultEntryPayload, RankScorePayload,
        };
        use ime_p2p_quic::{P2pServer, PlatformKind, TrustedPeer, sha384_bytes};

        let mobile_id = MlDsa87Identity::generate().expect("mobile id");
        let pc_id = MlDsa87Identity::generate().expect("pc id");
        let rt = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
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
        let rank_mode = Arc::new(std::sync::atomic::AtomicU8::new(0));
        // 0 = delay 55ms and promote last candidate; 1 = return local[0] unchanged; 2 = stall forever (for cancel test).
        let rank_mode_srv = Arc::clone(&rank_mode);
        let server_handle = std::thread::spawn(move || {
            rt.block_on(async move {
                if let Ok(Some(conn)) = server.accept().await {
                    while let Ok(frame) = recv_cnip_datagram(&conn).await {
                        let conn_reply = conn.clone();
                        let mode = rank_mode_srv.load(Ordering::Acquire);
                        tokio::spawn(async move {
                            match frame.header.kind {
                                MessageKind::RankRequest => {
                                    let req = RankRequestPayload::decode(&frame.payload).expect("rank req");
                                    if mode == 2 {
                                        tokio::time::sleep(Duration::from_millis(500)).await;
                                        return;
                                    }
                                    if mode == 0 {
                                        tokio::time::sleep(Duration::from_millis(55)).await;
                                    }
                                    let scores: Vec<RankScorePayload> = if mode == 0 {
                                        req.candidates
                                            .iter()
                                            .rev()
                                            .enumerate()
                                            .map(|(i, c)| RankScorePayload {
                                                stable_id: c.stable_id,
                                                score: 100.0 - i as f32,
                                            })
                                            .collect()
                                    } else {
                                        req.candidates
                                            .iter()
                                            .enumerate()
                                            .map(|(i, c)| RankScorePayload {
                                                stable_id: c.stable_id,
                                                score: 100.0 - i as f32,
                                            })
                                            .collect()
                                    };
                                    let payload = RankResponsePayload {
                                        context_epoch: req.context_epoch,
                                        pool_revision: req.pool_revision,
                                        model_id: "mock".to_owned(),
                                        model_version: "1".to_owned(),
                                        inference_us: 200,
                                        scores,
                                    }
                                    .encode()
                                    .unwrap();
                                    let reply = Frame::new(
                                        MessageKind::RankResponse,
                                        payload,
                                        frame.header.session_nonce,
                                        frame.header.request_id,
                                        frame.header.context_id,
                                        frame.header.generation,
                                    )
                                    .unwrap();
                                    let _ = send_cnip_datagram(&conn_reply, &reply);
                                }
                                MessageKind::NextWordRequest => {
                                    let req = NextWordRequestPayload::decode(&frame.payload)
                                        .expect("next word req");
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
                                    let payload = NextWordResponsePayload {
                                        context_epoch: req.context_epoch,
                                        pool_revision: req.pool_revision,
                                        inference_us: 100,
                                        entries,
                                    }
                                    .encode()
                                    .unwrap();
                                    let reply = Frame::new(
                                        MessageKind::NextWordResponse,
                                        payload,
                                        frame.header.session_nonce,
                                        frame.header.request_id,
                                        frame.header.context_id,
                                        frame.header.generation,
                                    )
                                    .unwrap();
                                    let _ = send_cnip_datagram(&conn_reply, &reply);
                                }
                                _ => {}
                            }
                        });
                    }
                }
                server.close();
            });
        });

        let session = MobileImeSession::new(RunMode::SmartCollaborative).expect("session");
        let mut blob = DeviceCredentialsBlob::new_unlinked([0x77; 16], &mobile_id);
        blob.trusted_peers.push(TrustedPeer {
            device_id: [0x88; 16],
            device_name: "Mux-PC".to_owned(),
            platform: PlatformKind::Windows,
            can_serve_compute: true,
            pubkey_sha384: sha384_bytes(pc_id.public_key_bytes()).to_vec(),
            mldsa87_pubkey: pc_id.public_key_bytes().to_vec(),
            mdns_secret: None,
            hub_only: false,
        });
        session
            .configure_p2p_peer(blob.to_json_bytes().unwrap(), server_addr.to_string())
            .unwrap();
        assert!(session.wakeup_peer());

        // 1) Concurrent RankRequest (gen=g1, 55ms delay) + NextWordRequest (gen=g2, immediate reply)
        //    must BOTH succeed via the single datagram RX router without stealing each other's frame.
        let epoch = 50_u64;
        let gen_rank = session.next_generation(epoch);
        let sess_rank = Arc::clone(&session);
        let rank_thread = std::thread::spawn(move || {
            sess_rank
                .request_remote_rerank_stable(
                    InputFieldClass::Normal,
                    epoch,
                    gen_rank,
                    "ma nong".to_owned(),
                    "当".to_owned(),
                    vec!["码农".to_owned(), "马农".to_owned(), "麻农".to_owned()],
                    vec![10.0, 9.0, 8.0],
                    false,
                    120,
                )
                .unwrap()
        });
        std::thread::sleep(Duration::from_millis(10));
        // `active_peer_info()` must return immediately without blocking on the in-flight RankRequest.
        let info_start = Instant::now();
        assert!(session.active_peer_info().is_some());
        assert!(info_start.elapsed() < Duration::from_millis(25));

        let nw_res = session
            .request_remote_next_word_rerank(
                InputFieldClass::Normal,
                epoch,
                gen_rank, // deliberately same generation number to prove (kind, gen) keying!
                "今天".to_owned(),
                "今天".to_owned(),
                vec!["我们".to_owned(), "天气".to_owned()],
                120,
            )
            .unwrap();
        let rank_res = rank_thread.join().unwrap();
        // Because `gen_rank` matches `self.generation`, both succeed and don't collide!
        assert!(nw_res.used_remote, "NextWordRequest must not be stolen by RankRequest");
        assert!(rank_res.used_remote, "RankRequest must not be stolen by NextWordRequest");
        assert!(rank_res.locked_first);
        assert_eq!(rank_res.candidates[0].text, "码农");
        assert!(!rank_res.candidates[0].from_remote);
        assert_eq!(rank_res.candidates[1].text, "麻农");
        assert!(rank_res.candidates[1].from_remote);
        assert_eq!(rank_res.candidates[1].tag, "pc");

        // 2) When allow_top1_replace == false and remote[0] == local[0], used_remote == true
        //    but candidates[0] has from_remote == false, tag == "", annotation == "".
        rank_mode.store(1, Ordering::Release);
        let gen_same = session.next_generation(epoch);
        let same_res = session
            .request_remote_rerank_stable(
                InputFieldClass::Normal,
                epoch,
                gen_same,
                "ma nong".to_owned(),
                String::new(),
                vec!["码农".to_owned(), "马农".to_owned()],
                vec![10.0, 9.0],
                false,
                120,
            )
            .unwrap();
        assert!(same_res.used_remote);
        assert!(same_res.locked_first);
        assert_eq!(same_res.candidates[0].text, "码农");
        assert!(!same_res.candidates[0].from_remote);
        assert!(same_res.candidates[0].tag.is_empty());
        assert!(same_res.candidates[0].annotation.is_empty());

        // 3) cancel_remote_rerank() immediately exits an in-flight stalled request without bumping timeouts.
        rank_mode.store(2, Ordering::Release);
        let gen_cancel = session.next_generation(epoch);
        let sess_cancel = Arc::clone(&session);
        let cancel_start = Instant::now();
        let cancel_handle = std::thread::spawn(move || {
            sess_cancel
                .request_remote_rerank_stable(
                    InputFieldClass::Normal,
                    epoch,
                    gen_cancel,
                    "ma nong".to_owned(),
                    String::new(),
                    vec!["码农".to_owned(), "马农".to_owned()],
                    vec![10.0, 9.0],
                    false,
                    120,
                )
                .unwrap()
        });
        std::thread::sleep(Duration::from_millis(15));
        session.cancel_remote_rerank();
        let cancelled = cancel_handle.join().unwrap();
        assert!(!cancelled.used_remote);
        assert!(
            cancel_start.elapsed() < Duration::from_millis(90),
            "cancel should exit promptly: {:?}",
            cancel_start.elapsed()
        );
        assert!(!cancelled.timed_out, "cancellation must not set timed_out");
        let timeouts = session
            .p2p
            .lock()
            .unwrap()
            .as_ref()
            .unwrap()
            .consecutive_timeouts;
        assert_eq!(timeouts, 0, "cancellation must not count as network timeout");

        // 4) Real timeout sets timed_out == true and bumps consecutive_timeouts.
        let gen_timeout = session.next_generation(epoch);
        let timed_out_res = session
            .request_remote_rerank_stable(
                InputFieldClass::Normal,
                epoch,
                gen_timeout,
                "ma nong".to_owned(),
                String::new(),
                vec!["码农".to_owned(), "马农".to_owned()],
                vec![10.0, 9.0],
                false,
                25,
            )
            .unwrap();
        assert!(!timed_out_res.used_remote);
        assert!(timed_out_res.timed_out, "real wait timeout must set timed_out");
        let timeouts_after = session
            .p2p
            .lock()
            .unwrap()
            .as_ref()
            .unwrap()
            .consecutive_timeouts;
        assert_eq!(timeouts_after, 1);

        // 5) Healthy connection with oversized pinyin (prepare returns Ok(None)) must return
        //    used_remote == false && timed_out == false without bumping consecutive_timeouts.
        let skipped = session
            .request_remote_rerank_stable(
                InputFieldClass::Normal,
                epoch,
                gen_timeout + 1,
                "a ".repeat(40).trim().to_owned(),
                String::new(),
                vec!["啊".to_owned(), "阿".to_owned()],
                vec![1.0, 0.5],
                false,
                80,
            )
            .unwrap();
        assert!(!skipped.used_remote);
        assert!(!skipped.timed_out, "skipped request must not set timed_out");
        assert_eq!(
            session
                .p2p
                .lock()
                .unwrap()
                .as_ref()
                .unwrap()
                .consecutive_timeouts,
            1
        );

        // 6) Disconnected peer returns used_remote == false && timed_out == false.
        session.sleep_p2p();
        let offline = session
            .request_remote_rerank_stable(
                InputFieldClass::Normal,
                epoch,
                gen_timeout + 2,
                "ma nong".to_owned(),
                String::new(),
                vec!["码农".to_owned(), "马农".to_owned()],
                vec![10.0, 9.0],
                false,
                80,
            )
            .unwrap();
        assert!(!offline.used_remote);
        assert!(!offline.timed_out, "offline peer must not set timed_out");

        drop(session);
        server_handle.join().unwrap();
    }

    #[test]
    fn remote_rerank_validates_caller_epoch_and_generation_without_next_generation() {
        use ime_ipc_protocol::{
            NEXT_WORD_RESULT_FLAG_NEURAL, NextWordResultEntryPayload, RankScorePayload,
        };
        use ime_p2p_quic::{P2pServer, PlatformKind, TrustedPeer, sha384_bytes};

        let mobile_id = MlDsa87Identity::generate().expect("mobile id");
        let pc_id = MlDsa87Identity::generate().expect("pc id");
        let rt = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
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
        let server_handle = std::thread::spawn(move || {
            rt.block_on(async move {
                if let Ok(Some(conn)) = server.accept().await {
                    while let Ok(frame) = recv_cnip_datagram(&conn).await {
                        match frame.header.kind {
                            MessageKind::RankRequest => {
                                let req = RankRequestPayload::decode(&frame.payload).unwrap();
                                let scores: Vec<RankScorePayload> = req
                                    .candidates
                                    .iter()
                                    .rev()
                                    .enumerate()
                                    .map(|(i, c)| RankScorePayload {
                                        stable_id: c.stable_id,
                                        score: 50.0 - i as f32,
                                    })
                                    .collect();
                                let payload = RankResponsePayload {
                                    context_epoch: req.context_epoch,
                                    pool_revision: req.pool_revision,
                                    model_id: "mock".to_owned(),
                                    model_version: "1".to_owned(),
                                    inference_us: 150,
                                    scores,
                                }
                                .encode()
                                .unwrap();
                                let reply = Frame::new(
                                    MessageKind::RankResponse,
                                    payload,
                                    frame.header.session_nonce,
                                    frame.header.request_id,
                                    frame.header.context_id,
                                    frame.header.generation,
                                )
                                .unwrap();
                                let _ = send_cnip_datagram(&conn, &reply);
                            }
                            MessageKind::NextWordRequest => {
                                let req = NextWordRequestPayload::decode(&frame.payload).unwrap();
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
                                let payload = NextWordResponsePayload {
                                    context_epoch: req.context_epoch,
                                    pool_revision: req.pool_revision,
                                    inference_us: 100,
                                    entries,
                                }
                                .encode()
                                .unwrap();
                                let reply = Frame::new(
                                    MessageKind::NextWordResponse,
                                    payload,
                                    frame.header.session_nonce,
                                    frame.header.request_id,
                                    frame.header.context_id,
                                    frame.header.generation,
                                )
                                .unwrap();
                                let _ = send_cnip_datagram(&conn, &reply);
                            }
                            _ => {}
                        }
                    }
                }
                server.close();
            });
        });

        let session = MobileImeSession::new(RunMode::SmartCollaborative).expect("session");
        let mut blob = DeviceCredentialsBlob::new_unlinked([0x33; 16], &mobile_id);
        blob.trusted_peers.push(TrustedPeer {
            device_id: [0x44; 16],
            device_name: "CallerGen-PC".to_owned(),
            platform: PlatformKind::Windows,
            can_serve_compute: true,
            pubkey_sha384: sha384_bytes(pc_id.public_key_bytes()).to_vec(),
            mldsa87_pubkey: pc_id.public_key_bytes().to_vec(),
            mdns_secret: None,
            hub_only: false,
        });
        session
            .configure_p2p_peer(blob.to_json_bytes().unwrap(), server_addr.to_string())
            .unwrap();
        assert!(session.wakeup_peer());

        // Deliberately NEVER call `session.next_generation()`!
        // `self.context_epoch` and `self.generation` remain at constructor defaults (1, 1).
        let caller_epoch = 3_u64;
        let caller_gen = 7_u64;

        let stable = session
            .request_remote_rerank_stable(
                InputFieldClass::Normal,
                caller_epoch,
                caller_gen,
                "ma nong".to_owned(),
                "当".to_owned(),
                vec!["码农".to_owned(), "马农".to_owned()],
                vec![10.0, 9.0],
                false,
                120,
            )
            .unwrap();
        assert!(stable.used_remote, "must fuse using caller (epoch=3, gen=7)");
        assert!(!stable.timed_out);
        assert!(stable.locked_first);
        assert_eq!(stable.candidates[0].text, "码农");
        assert_eq!(stable.candidates[1].text, "马农");
        assert!(stable.candidates[1].from_remote);

        let legacy = session
            .request_remote_rerank(
                InputFieldClass::Normal,
                caller_epoch,
                caller_gen + 1,
                "ma nong".to_owned(),
                "当".to_owned(),
                vec!["码农".to_owned(), "马农".to_owned()],
                120,
            )
            .unwrap();
        assert!(legacy.used_remote, "request_remote_rerank must use caller epoch/gen");
        assert!(!legacy.timed_out);

        let nw = session
            .request_remote_next_word_rerank(
                InputFieldClass::Normal,
                caller_epoch,
                caller_gen + 2,
                "今天".to_owned(),
                "今天".to_owned(),
                vec!["我们".to_owned(), "天气".to_owned()],
                120,
            )
            .unwrap();
        assert!(nw.used_remote, "request_remote_next_word_rerank must use caller epoch/gen");
        assert!(!nw.timed_out);
        assert!(nw.candidates.iter().any(|c| c.text == "天气" && c.from_remote));

        assert_eq!(*session.context_epoch.lock().unwrap(), 1);
        assert_eq!(*session.generation.lock().unwrap(), 1);

        session.sleep_p2p();
        drop(session);
        server_handle.join().unwrap();
    }

    #[test]
    fn mid_session_peer_disconnect_clears_active_peer_info_and_stale_close_preserves_new_conn() {
        use ime_p2p_quic::{P2pServer, PlatformKind, TrustedPeer, sha384_bytes};

        let mobile_id = MlDsa87Identity::generate().expect("mobile id");
        let pc_id = MlDsa87Identity::generate().expect("pc id");
        let rt = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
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
        let (close_first_tx, close_first_rx) = tokio::sync::oneshot::channel::<()>();
        let (close_on_req_tx, close_on_req_rx) = tokio::sync::oneshot::channel::<()>();
        let (keep_alive_tx, keep_alive_rx) = tokio::sync::oneshot::channel::<()>();
        let server_handle = std::thread::spawn(move || {
            rt.block_on(async move {
                // Connection 1: close when signaled (tests passive close -> active_peer_info() == None).
                let c1 = server.accept().await.unwrap().unwrap();
                let _ = close_first_rx.await;
                c1.close(0u32.into(), b"server-bye");

                // Connection 2: wait for RankRequest, then immediately close mid-flight (tests Closed branch).
                let c2 = server.accept().await.unwrap().unwrap();
                let _ = close_on_req_rx.await;
                if let Ok(Ok(_)) =
                    tokio::time::timeout(Duration::from_secs(2), recv_cnip_datagram(&c2)).await
                {
                    c2.close(0u32.into(), b"mid-flight-drop");
                }

                // Connection 3: stays alive while a stale waiter from C2 closes.
                let c3 = server.accept().await.unwrap().unwrap();
                let _ = keep_alive_rx.await;
                c3.close(0u32.into(), b"done");
                server.close();
            });
        });

        let session = MobileImeSession::new(RunMode::SmartCollaborative).expect("session");
        let mut blob = DeviceCredentialsBlob::new_unlinked([0x91; 16], &mobile_id);
        blob.trusted_peers.push(TrustedPeer {
            device_id: [0x92; 16],
            device_name: "Drop-PC".to_owned(),
            platform: PlatformKind::Windows,
            can_serve_compute: true,
            pubkey_sha384: sha384_bytes(pc_id.public_key_bytes()).to_vec(),
            mldsa87_pubkey: pc_id.public_key_bytes().to_vec(),
            mdns_secret: None,
            hub_only: false,
        });
        session
            .configure_p2p_peer(blob.to_json_bytes().unwrap(), server_addr.to_string())
            .unwrap();

        // 1) Passive disconnect: server closes C1 -> active_peer_info() immediately reflects None.
        assert!(session.wakeup_peer());
        assert!(session.active_peer_info().is_some());
        let _ = close_first_tx.send(());
        let mut cleared = false;
        for _ in 0..40 {
            if session.active_peer_info().is_none() {
                cleared = true;
                break;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        assert!(cleared, "active_peer_info() must return None once conn is closed");

        // 2) Mid-flight disconnect on current conn -> cleans conn/active_peer and bumps timeout.
        assert!(session.wakeup_peer());
        assert!(session.active_peer_info().is_some());
        let _ = close_on_req_tx.send(());
        let mid_res = session
            .request_remote_rerank_stable(
                InputFieldClass::Normal,
                10,
                1,
                "ma nong".to_owned(),
                String::new(),
                vec!["码农".to_owned(), "马农".to_owned()],
                vec![10.0, 9.0],
                false,
                120,
            )
            .unwrap();
        assert!(!mid_res.used_remote);
        assert!(mid_res.timed_out);
        assert!(session.active_peer_info().is_none());
        {
            let guard = session.p2p.lock().unwrap();
            let st = guard.as_ref().unwrap();
            assert!(st.conn.is_none(), "dead current conn must be cleared");
            assert_eq!(st.consecutive_timeouts, 1);
        }

        // 3) Replaced-connection guard: a stale waiter belonging to an old conn hitting Closed
        //    must return (used_remote=false, timed_out=false), keep C3 alive, and keep timeouts=0.
        assert!(session.wakeup_peer());
        let c3_id = {
            let mut guard = session.p2p.lock().unwrap();
            let st = guard.as_mut().unwrap();
            st.consecutive_timeouts = 0;
            st.conn.as_ref().unwrap().stable_id()
        };
        let alt_pc_id = MlDsa87Identity::generate().expect("alt pc");
        let alt_rt = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(1)
            .enable_all()
            .build()
            .unwrap();
        let (alt_server, alt_addr) = {
            let _g = alt_rt.enter();
            let s = P2pServer::bind(
                SocketAddr::from((Ipv4Addr::LOCALHOST, 0)),
                &alt_pc_id,
                TrustPolicy::PinnedPubkeys(vec![mobile_id.public_key_array()]),
            )
            .unwrap();
            let addr = s.local_addr().unwrap();
            (s, addr)
        };
        let (alt_done_tx, alt_done_rx) = tokio::sync::oneshot::channel::<()>();
        let alt_srv = std::thread::spawn(move || {
            alt_rt.block_on(async move {
                let c = alt_server.accept().await.unwrap().unwrap();
                let _ = alt_done_rx.await;
                c.close(0u32.into(), b"alt-done");
                alt_server.close();
            });
        });
        let alt_client_rt = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(1)
            .enable_all()
            .build()
            .unwrap();
        let alt_conn = {
            let _g = alt_client_rt.enter();
            let cli = P2pClient::new(
                SocketAddr::from((Ipv4Addr::LOCALHOST, 0)),
                &mobile_id,
                TrustPolicy::PinnedPubkeys(vec![alt_pc_id.public_key_array()]),
            )
            .unwrap();
            alt_client_rt.block_on(cli.connect(alt_addr)).unwrap()
        };
        let alt_conn_id = alt_conn.stable_id();
        assert_ne!(alt_conn_id, c3_id);

        let old_waiters = {
            let guard = session.p2p.lock().unwrap();
            Arc::clone(&guard.as_ref().unwrap().datagram_waiters)
        };
        let sess_stale = Arc::clone(&session);
        let stale_thread = std::thread::spawn(move || {
            sess_stale
                .request_remote_rerank_stable(
                    InputFieldClass::Normal,
                    11,
                    5,
                    "ma nong".to_owned(),
                    String::new(),
                    vec!["码农".to_owned(), "马农".to_owned()],
                    vec![10.0, 9.0],
                    false,
                    120,
                )
                .unwrap()
        });
        // Wait until the request registered its waiter in C3's waiter map.
        for _ in 0..40 {
            if !old_waiters.lock().unwrap().is_empty() {
                break;
            }
            std::thread::sleep(Duration::from_millis(2));
        }
        // Replace active connection with `alt_conn` (different stable_id), then drop old waiters.
        {
            let mut guard = session.p2p.lock().unwrap();
            let st = guard.as_mut().unwrap();
            st.conn = Some(alt_conn.clone());
            st.datagram_waiters = Arc::new(Mutex::new(HashMap::new()));
            st.consecutive_timeouts = 0;
        }
        old_waiters.lock().unwrap().clear();

        let stale_res = stale_thread.join().unwrap();
        assert!(!stale_res.used_remote);
        assert!(
            !stale_res.timed_out,
            "Closed waiter from replaced conn must not report timed_out"
        );
        {
            let guard = session.p2p.lock().unwrap();
            let st = guard.as_ref().unwrap();
            assert_eq!(
                st.conn.as_ref().map(|c| c.stable_id()),
                Some(alt_conn_id),
                "stale Closed must NOT close the newly replaced connection"
            );
            assert_eq!(
                st.consecutive_timeouts, 0,
                "stale Closed must NOT bump consecutive_timeouts"
            );
        }
        assert!(session.active_peer_info().is_some());

        let _ = alt_done_tx.send(());
        let _ = keep_alive_tx.send(());
        session.sleep_p2p();
        drop(alt_conn);
        drop(alt_client_rt);
        drop(session);
        alt_srv.join().unwrap();
        server_handle.join().unwrap();
    }

    #[test]
    fn report_link_state_beacon_respects_safe001_and_reports_active_channel() {
        use std::io::{Read as _, Write as _};
        use std::sync::atomic::AtomicUsize;

        let sk = ime_p2p_quic::ClientSigningKey::generate("ck-beacon").unwrap();
        let mob_id = MlDsa87Identity::generate().unwrap();
        let pc_id = MlDsa87Identity::generate().unwrap();
        let pc_uuid = [0x42_u8; 16];
        let token = [0xCD_u8; DEVICE_TOKEN_BYTES];
        let passport = test_make_passport("beacon", now_unix_secs() + 86_400 * 10);

        let hits = Arc::new(AtomicUsize::new(0));
        let hits_bg = Arc::clone(&hits);
        let refresh_hits = Arc::new(AtomicUsize::new(0));
        let refresh_hits_bg = Arc::clone(&refresh_hits);
        let bodies = Arc::new(Mutex::new(Vec::<String>::new()));
        let bodies_bg = Arc::clone(&bodies);
        let stop = Arc::new(AtomicBool::new(false));
        let stop_bg = Arc::clone(&stop);

        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let hub_addr = listener.local_addr().unwrap();
        let hub_url = format!("http://{hub_addr}");
        listener.set_nonblocking(true).unwrap();

        let force_401 = Arc::new(AtomicBool::new(false));
        let force_401_bg = Arc::clone(&force_401);

        let hub_thread = std::thread::spawn(move || {
            while !stop_bg.load(Ordering::Acquire) {
                match listener.accept() {
                    Ok((mut stream, _)) => {
                        let _ = stream.set_nonblocking(false);
                        let _ = stream.set_read_timeout(Some(Duration::from_secs(1)));
                        let mut raw = Vec::new();
                        let mut tmp = [0_u8; 1024];
                        let mut expected_total: Option<usize> = None;
                        while raw.len() < 8192 {
                            match stream.read(&mut tmp) {
                                Ok(0) => break,
                                Ok(n) => {
                                    raw.extend_from_slice(&tmp[..n]);
                                    if expected_total.is_none() {
                                        if let Some(pos) =
                                            raw.windows(4).position(|w| w == b"\r\n\r\n")
                                        {
                                            let hdr = String::from_utf8_lossy(&raw[..pos]);
                                            let cl = hdr
                                                .lines()
                                                .find_map(|l| {
                                                    let (k, v) = l.split_once(':')?;
                                                    k.trim()
                                                        .eq_ignore_ascii_case("content-length")
                                                        .then(|| v.trim().parse::<usize>().ok())
                                                        .flatten()
                                                })
                                                .unwrap_or(0);
                                            expected_total = Some(pos + 4 + cl);
                                        }
                                    }
                                    if expected_total.is_some_and(|need| raw.len() >= need) {
                                        break;
                                    }
                                }
                                Err(_) => break,
                            }
                        }
                        let req = String::from_utf8_lossy(&raw).to_string();
                        if req.starts_with("POST /api/v1/ime/link-state ") {
                            hits_bg.fetch_add(1, Ordering::AcqRel);
                            bodies_bg.lock().unwrap().push(req);
                            let resp = if force_401_bg.load(Ordering::Acquire) {
                                "HTTP/1.1 401 Unauthorized\r\nContent-Type: application/json\r\nContent-Length: 33\r\nConnection: close\r\n\r\n{\"error\":{\"code\":\"auth_revoked\"}}"
                            } else {
                                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: 11\r\nConnection: close\r\n\r\n{\"ok\":true}"
                            };
                            let _ = stream.write_all(resp.as_bytes());
                            let _ = stream.flush();
                            let _ = stream.shutdown(std::net::Shutdown::Write);
                        } else if req.starts_with("POST /api/v1/ime/passport/refresh ") {
                            refresh_hits_bg.fetch_add(1, Ordering::AcqRel);
                            let resp = "HTTP/1.1 401 Unauthorized\r\nContent-Type: application/json\r\nContent-Length: 27\r\nConnection: close\r\n\r\n{\"error\":{\"code\":\"unauth\"}}";
                            let _ = stream.write_all(resp.as_bytes());
                            let _ = stream.flush();
                            let _ = stream.shutdown(std::net::Shutdown::Write);
                        } else {
                            let resp = "HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n";
                            let _ = stream.write_all(resp.as_bytes());
                            let _ = stream.flush();
                            let _ = stream.shutdown(std::net::Shutdown::Write);
                        }
                    }
                    Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                        std::thread::sleep(Duration::from_millis(10));
                    }
                    Err(_) => break,
                }
            }
        });

        let mut blob = DeviceCredentialsBlob::new_unlinked([0x09; 16], &mob_id);
        blob.hub_base_url = hub_url.clone();
        blob.device_token = Some(token);
        blob.trusted_peers
            .push(make_relay_test_peer(pc_uuid, "Desk-PC", &pc_id, false));

        let session = MobileImeSession::new(RunMode::SmartCollaborative).unwrap();
        session
            .configure_p2p_peer(blob.to_json_bytes().unwrap(), String::new())
            .unwrap();
        {
            let mut slot = session.p2p.lock().unwrap();
            test_seed_cloud_state(slot.as_mut().unwrap(), &sk, &hub_url, &passport);
        }

        // SAFE-001: Password input MUST send ZERO HTTP traffic and return empty reason.
        {
            let mut slot = session.p2p.lock().unwrap();
            slot.as_mut().unwrap().last_direct_fail_reason = "peer_offline".to_owned();
        }
        assert_eq!(session.last_direct_fail_reason(InputFieldClass::Password), "");
        assert!(!session.report_link_state_beacon(
            InputFieldClass::Password,
            "connected".to_owned(),
            String::new(),
        ));
        assert_eq!(hits.load(Ordering::Acquire), 0);

        // LocalOnly mode MUST send ZERO HTTP traffic and return empty reason.
        session.set_run_mode(RunMode::LocalOnly);
        assert_eq!(session.last_direct_fail_reason(InputFieldClass::Normal), "");
        assert!(!session.report_link_state_beacon(
            InputFieldClass::Normal,
            "offline".to_owned(),
            "peer_offline".to_owned(),
        ));
        assert_eq!(hits.load(Ordering::Acquire), 0);

        // Connected state WITHOUT an active live peer MUST NOT send an empty-channel beacon!
        session.set_run_mode(RunMode::SmartCollaborative);
        assert_eq!(
            session.last_direct_fail_reason(InputFieldClass::Normal),
            "peer_offline"
        );
        assert!(!session.report_link_state_beacon(
            InputFieldClass::Normal,
            "connected".to_owned(),
            String::new(),
        ));
        assert_eq!(hits.load(Ordering::Acquire), 0);

        // Normal SmartCollaborative offline report carries last_direct_fail_reason + Passport + nat_type.
        assert!(session.report_link_state_beacon(
            InputFieldClass::Normal,
            "offline".to_owned(),
            String::new(),
        ));
        assert_eq!(hits.load(Ordering::Acquire), 1);

        // Sleeping report clears failure reason.
        assert!(session.report_link_state_beacon(
            InputFieldClass::Normal,
            "sleeping".to_owned(),
            String::new(),
        ));
        assert_eq!(hits.load(Ordering::Acquire), 2);

        // HTTP 401 on cloud link-state beacon verifies with imehub /passport/refresh; imehub 401 triggers eviction cleanly.
        force_401.store(true, Ordering::Release);
        assert!(!session.report_link_state_beacon(
            InputFieldClass::Normal,
            "offline".to_owned(),
            String::new(),
        ));
        assert_eq!(hits.load(Ordering::Acquire), 3);
        assert_eq!(refresh_hits.load(Ordering::Acquire), 1);
        assert!(
            session.take_hub_unauthorized_token_sha384().is_some(),
            "imehub-verified 401 on link-state beacon must emit hub_unauthorized_token_sha384"
        );

        stop.store(true, Ordering::Release);
        hub_thread.join().unwrap();

        let captured = bodies.lock().unwrap();
        assert!(captured[0].contains("Bearer v1.rk-1."));
        assert!(captured[0].contains("\"state\":\"offline\""));
        assert!(captured[0].contains("\"direct_fail_reason\":\"peer_offline\""));
        assert!(captured[0].contains("\"nat_type\":"));
        assert!(captured[1].contains("\"state\":\"sleeping\""));
        assert!(captured[1].contains("\"direct_fail_reason\":\"\""));
    }

    #[test]
    #[ignore = "requires CNIME_TEST_ASSETS_DIR pointing to locked system.lexicon + lattice-lm.bin"]
    fn real_assets_t9_diagnostic() {
        let dir = std::env::var("CNIME_TEST_ASSETS_DIR").expect("CNIME_TEST_ASSETS_DIR");
        let lex = format!("{dir}/system.lexicon");
        let lm = format!("{dir}/model-runtime/lattice-lm.bin");
        let session = MobileImeSession::new(RunMode::LocalOnly).expect("session");
        session
            .load_lexicon_files(lex, Some(lm))
            .expect("load real assets");
        for digits in [
            "785432",
            "785432'",
            "64426",
            "626664",
            "942642",
            "94126",
            "6442",
            "583",
            "7487832",
            "94664",
            "7449265434",
        ] {
            let res = session
                .decode_t9(Vec::new(), digits.to_owned(), String::new(), 12)
                .expect("decode_t9");
            let summary: Vec<String> = res
                .candidates
                .iter()
                .map(|c| {
                    format!(
                        "{}({}|cons={}|tail={}|s={:?})",
                        c.text, c.pinyin, c.consumed_bytes, c.is_tail_completion, c.score_milli
                    )
                })
                .collect();
            let sb: Vec<String> = res
                .sidebar
                .iter()
                .take(8)
                .map(|s| format!("{}:{:?}", s.syllable, s.kind))
                .collect();
            println!(
                "[{digits}] disp={} norm={} exact={} matched={} ambig={}\n  cands={}\n  sidebar={}",
                res.pinyin_display,
                res.normalized_pinyin,
                res.exact_candidate_count,
                res.matched_digits_bytes,
                res.has_ambiguous_readings,
                summary.join(", "),
                sb.join(", "),
            );
            match digits {
                "785432" => {
                    assert!(!res.candidates[0].is_tail_completion);
                    assert_eq!(res.candidates[0].pinyin, "qu li fa");
                    assert_eq!(res.matched_digits_bytes, 6);
                    for word in ["普及到", "普吉岛"] {
                        let row = res
                            .candidates
                            .iter()
                            .find(|c| c.text == word)
                            .unwrap_or_else(|| panic!("expected tail hint {word}"));
                        assert!(row.is_tail_completion, "{word} must be tail completion");
                    }
                    let last_exact = res
                        .candidates
                        .iter()
                        .rposition(|c| !c.is_tail_completion && c.consumed_bytes == 0)
                        .expect("exact candidates");
                    let first_tail = res
                        .candidates
                        .iter()
                        .position(|c| c.is_tail_completion)
                        .expect("tail candidates");
                    assert!(last_exact < first_tail, "exact must precede tail completions");
                }
                "785432'" => {
                    assert_eq!(res.matched_digits_bytes, 7);
                    assert!(res.pinyin_display.ends_with('\''));
                    assert!(res.candidates.iter().all(|c| !c.is_tail_completion));
                    assert_eq!(res.candidates[0].pinyin, "qu li fa");
                }
                "64426" => {
                    assert_eq!(res.candidates[0].text, "你好");
                    assert!(!res.candidates[0].is_tail_completion);
                }
                "626664" => {
                    assert_eq!(res.candidates[0].text, "码农");
                    assert!(!res.candidates[0].is_tail_completion);
                }
                "94126" => {
                    assert_eq!(res.candidates[0].text, "西安");
                    assert!(!res.candidates[0].is_tail_completion);
                }
                "7487832" => {
                    assert_eq!(res.candidates[0].text, "输入法");
                    assert!(!res.candidates[0].is_tail_completion);
                }
                "6442" => {
                    assert!(matches!(res.candidates[0].pinyin.as_str(), "mi ha" | "ni ha"));
                    assert!(!res.candidates[0].is_tail_completion);
                    assert_eq!(res.exact_candidate_count, 4);
                    assert!(
                        res.candidates
                            .iter()
                            .any(|c| c.text == "你好" && c.is_tail_completion)
                    );
                }
                _ => {}
            }
        }
        // Component breakdown for multi-reading calibration audit (626664, 785432, 6442).
        let guard = session.assets.lock().unwrap();
        let mut dec = ime_lexicon::IncrementalDecoder::default();
        for digits in ["626664", "785432", "6442"] {
            let t9 = dec
                .resolve_t9(&guard.lexicon, &[], digits, 16, 16, T9Weights::default())
                .unwrap();
            println!("=== BREAKDOWN [{digits}] has_exact={} ===", t9.has_exact_paths);
            println!("  penalties={:?}", t9.path_penalties);
            println!("  priors={:?}", t9.path_priors);
            println!("  is_tail={:?}", t9.path_is_tail);
            let min_syls = t9
                .path_penalties
                .iter()
                .filter(|(k, p)| **p <= 0.01 && !t9.path_is_tail.get(*k).copied().unwrap_or(false))
                .map(|(k, _)| k.split_ascii_whitespace().count())
                .min()
                .unwrap_or(1);
            let (c1, c2) = guard.hybrid_lm.char_context_state("");
            let (w1, w2) = guard.hybrid_lm.word_context_state("");
            for cand in t9.recall_candidates.iter().take(12) {
                let lex = guard
                    .lexicon
                    .path_lexical_score(&cand.terms, &cand.term_pinyin, min_syls)
                    .unwrap()
                    .unwrap_or(f32::NAN);
                let pen = t9.path_penalties.get(&cand.pinyin).copied().unwrap_or(0.0);
                let pri = t9.path_priors.get(&cand.pinyin).copied().unwrap_or(0.0);
                let tail = t9.path_is_tail.get(&cand.pinyin).copied().unwrap_or(false);
                let (clp, unk) = guard.hybrid_lm.score_char_with_state(c1, c2, &cand.term);
                let pmi = guard.hybrid_lm.score_word_pmi_with_state(w1, w2, &cand.terms);
                let w = EngineWeights::default();
                let tot = (lex - pen) + w.lm_weight * clp + w.collocation_weight * pmi + pri;
                println!(
                    "  {} ({}) terms={:?} tail={} unk={} lex={:.2} pen={:.2} pri={:.2} clp={:.2} pmi={:.2} tot={:.2}",
                    cand.term, cand.pinyin, cand.terms, tail, unk, lex, pen, pri, clp, pmi, tot
                );
            }
        }
    }

    #[test]
    fn android_record_selection_competitive_choice_contract_a7() {
        let session = MobileImeSession::new(RunMode::LocalOnly).expect("session");
        let default_id = stable_candidate_id("码农", "ma nong");
        let alt_id = stable_candidate_id("马农", "ma nong");
        let bucket = current_learning_time_bucket();

        // Unconditional default Top-1 accept (`rejected_top_text = None`) with no prior
        // competition must NOT write `CNIME|choice|v1|` (prevents Android M3a default echo-chamber).
        for _ in 0..3 {
            assert!(session.record_selection(
                InputFieldClass::Normal,
                "manong".to_owned(),
                "码农".to_owned(),
                "ma nong".to_owned(),
                String::new(),
                None,
            ));
        }
        {
            let guard = session.user_data.read().unwrap();
            assert_eq!(
                guard.data.candidate_choice_count(default_id, false, bucket, false),
                0.0,
                "unconditional default accept must not increment CNIME|choice|v1|"
            );
        }

        // Accepting a contextually-promoted default Top-1 (`left_context != ""`,
        // `rejected_top_text = None`) for a statically non-default word must NOT increment
        // `CNIME|choice|v1|` when no prior competition exists in that context class.
        assert!(session.record_selection(
            InputFieldClass::Normal,
            "manong".to_owned(),
            "马农".to_owned(),
            "ma nong".to_owned(),
            "骑马的".to_owned(),
            None,
        ));
        {
            let guard = session.user_data.read().unwrap();
            assert_eq!(
                guard.data.candidate_choice_count(alt_id, true, bucket, false),
                0.0,
                "contextual default accept must not increment CNIME|choice|v1|"
            );
        }

        // Manual override (`rejected_top_text = Some("码农")`) DOES increment `CNIME|choice|v1|`.
        assert!(session.record_selection(
            InputFieldClass::Normal,
            "manong".to_owned(),
            "马农".to_owned(),
            "ma nong".to_owned(),
            String::new(),
            Some("码农".to_owned()),
        ));
        {
            let guard = session.user_data.read().unwrap();
            assert!(
                (guard.data.candidate_choice_count(alt_id, false, bucket, false) - 1.0).abs()
                    < 1e-4,
                "real manual override must increment CNIME|choice|v1|"
            );
        }

        // Once rival `马农` has competing choice count in `ma nong`, subsequently accepting
        // default `码农` (`rejected_top_text = None`) MUST also increment `码农` so dual-high-freq
        // anti-oscillation matches desktop `pipeline.rs`.
        assert!(session.record_selection(
            InputFieldClass::Normal,
            "manong".to_owned(),
            "码农".to_owned(),
            "ma nong".to_owned(),
            String::new(),
            None,
        ));
        {
            let guard = session.user_data.read().unwrap();
            assert!(
                (guard.data.candidate_choice_count(default_id, false, bucket, false) - 1.0).abs()
                    < 1e-4,
                "default accept in an already-competing bucket must track rival count for anti-oscillation"
            );
        }

        // SAFE-001: Password input class suppresses all selection recording.
        assert!(!session.record_selection(
            InputFieldClass::Password,
            "manong".to_owned(),
            "马农".to_owned(),
            "ma nong".to_owned(),
            String::new(),
            Some("码农".to_owned()),
        ));
        {
            let guard = session.user_data.read().unwrap();
            assert!(
                (guard.data.candidate_choice_count(alt_id, false, bucket, false) - 1.0).abs()
                    < 1e-4,
                "Password field must leave CNIME|choice|v1| untouched"
            );
        }
    }

    #[test]
    fn batch2_attach_lm_installs_standalone_extension_and_t9_user_data_direct_index_works() {
        // Verify `attach_lm` actually installs `standalone_table` on `Lexicon` so a standalone
        // character ranked past `STANDALONE_REACH` (12) is recalled by `decode_language_guided`.
        let standalone_chars = ime_lexicon::standalone_table::characters(
            &ime_lexicon::standalone_table::DEFAULT_STANDALONE_TERMS,
        );
        // Pick a standalone character with a positive change and place it past `reach = 12`
        // at its table weight (`weight_ln.exp()`) behind 13 fillers slightly above it so without
        // `attach_lm` it cannot be seen, while after `attach_lm` its boosted score beats the
        // trailing ordinary results (`top_k = 12`) and enters `decode_language_guided`.
        let (&probe_ch, probe_info) = standalone_chars
            .iter()
            .max_by(|a, b| a.1.change.total_cmp(&b.1.change))
            .expect("default standalone table must be non-empty");
        let probe_w = probe_info.weight_ln.exp();
        let mut entries = vec![
            SourceEntry {
                term: "你".into(),
                pinyin: "ni".into(),
                weight: 50_000.0,
            },
            SourceEntry {
                term: probe_ch.to_string(),
                pinyin: "ba".into(),
                weight: probe_w,
            },
        ];
        // Add 13 higher-weight distractors for `"ba"` so `probe_ch` sits past `reach = 12`.
        let fillers = [
            "巴", "把", "爸", "吧", "罢", "霸", "八", "拔", "跋", "靶", "坝", "芭", "疤",
        ];
        for (i, filler) in fillers.iter().enumerate() {
            if !filler.starts_with(probe_ch) {
                entries.push(SourceEntry {
                    term: (*filler).to_owned(),
                    pinyin: "ba".into(),
                    weight: probe_w * (1.5 - (i as f32) * 0.03),
                });
            }
        }
        let mut test_lex =
            Lexicon::from_bytes(ime_lexicon::encode(&entries).expect("encode test lex"))
                .expect("lex");
        let empty_lm = Stage1Assets::embedded_bootstrap()
            .expect("bootstrap")
            .hybrid_lm;
        let query_syls = vec!["ni".to_owned(), "ba".to_owned()];
        let before = test_lex
            .decode_language_guided(
                &query_syls,
                "",
                empty_lm.as_ref(),
                ime_lexicon::LanguageGuidedOptions {
                    edge_limit: ime_lexicon::standalone_table::STANDALONE_REACH,
                    beam_width: 16,
                    top_k: 12,
                    language_weight: 0.65,
                },
            )
            .expect("guided before attach_lm");
        let expected_pair = format!("你{probe_ch}");
        assert!(
            !before.iter().any(|r| r.text == expected_pair),
            "without attach_lm, char past reach=12 should not be recalled"
        );
        attach_lm(&mut test_lex, &empty_lm);
        let after = test_lex
            .decode_language_guided(
                &query_syls,
                "",
                empty_lm.as_ref(),
                ime_lexicon::LanguageGuidedOptions {
                    edge_limit: ime_lexicon::standalone_table::STANDALONE_REACH,
                    beam_width: 16,
                    top_k: 12,
                    language_weight: 0.65,
                },
            )
            .expect("guided after attach_lm");
        assert!(
            after.iter().any(|r| r.text == expected_pair),
            "attach_lm must install standalone_extension so '{expected_pair}' is recalled"
        );

        let session = MobileImeSession::new(RunMode::LocalOnly).expect("session");

        // Learn a domain compound not present in the tiny starter lexicon (`按需直连`).
        assert!(session.record_composed_term(
            InputFieldClass::Normal,
            "按需直连".to_owned(),
            "an xu zhi lian".to_owned(),
        ));
        // SAFE-001: Password field must NOT record or leak into T9 direct index.
        assert!(!session.record_composed_term(
            InputFieldClass::Password,
            "密码短语".to_owned(),
            "mi ma duan yu".to_owned(),
        ));

        // 1) Full T9 digits `26989445426` immediately recall `按需直连` at #1 (`consumed_bytes == 0`).
        let full = session
            .decode_t9(Vec::new(), "26989445426".to_owned(), String::new(), 12)
            .expect("decode full T9 digits");
        assert_eq!(full.candidates[0].text, "按需直连");
        assert_eq!(full.candidates[0].consumed_bytes, 0);
        assert_eq!(full.candidates[0].pinyin, "an xu zhi lian");

        // 2) Locked leading syllable `["an"]` + `"989445426"` recalls `按需直连` at #1.
        let locked = session
            .decode_t9(
                vec!["an".to_owned()],
                "989445426".to_owned(),
                String::new(),
                12,
            )
            .expect("decode locked T9 digits");
        assert_eq!(locked.candidates[0].text, "按需直连");
        assert_eq!(locked.candidates[0].consumed_bytes, 0);

        // 3) Jianpin `2995` recalls `按需直连` at #1.
        let jianpin = session
            .decode_t9(Vec::new(), "2995".to_owned(), String::new(), 12)
            .expect("decode jianpin");
        assert_eq!(jianpin.candidates[0].text, "按需直连");
        assert_eq!(jianpin.candidates[0].consumed_bytes, 0);

        // 4) Exact full-syllable `64` (`ni`) must NOT be hijacked by jianpin `你好` (`ni hao`).
        assert!(session.record_composed_term(
            InputFieldClass::Normal,
            "你好".to_owned(),
            "ni hao".to_owned(),
        ));
        let ni_res = session
            .decode_t9(Vec::new(), "64".to_owned(), String::new(), 12)
            .expect("decode 64");
        assert_ne!(
            ni_res.candidates[0].text, "你好",
            "exact full-syllable T9 input `64` (`ni`) must never be hijacked by jianpin `你好`"
        );

        // 5) Password term was never recorded.
        let pwd = session
            .decode_t9(Vec::new(), "6462382698".to_owned(), String::new(), 8)
            .expect("decode pwd digits");
        assert!(
            !pwd.candidates.iter().any(|c| c.text == "密码短语"),
            "SAFE-001 violation: password term surfaced in T9"
        );

        // 6) Disabling learning hides learned `按需直连` from T9 direct recall; re-enabling restores it.
        session.set_learning_enabled(false);
        let hidden = session
            .decode_t9(Vec::new(), "2995".to_owned(), String::new(), 8)
            .expect("decode with learning off");
        assert!(
            !hidden.candidates.iter().any(|c| c.text == "按需直连"),
            "learning_enabled=false must hide learned terms from T9 direct recall"
        );
        session.set_learning_enabled(true);
        let restored = session
            .decode_t9(Vec::new(), "2995".to_owned(), String::new(), 8)
            .expect("decode with learning restored");
        assert_eq!(restored.candidates[0].text, "按需直连");

        // 7) Locked syllable + jianpin (`["an"]` + `"995"`) and trailing separator (`"26'98'9445426'"`)
        //    recall `按需直连`, and Traditional display mode keeps both recall and `last_decode_meta`.
        let locked_jp = session
            .decode_t9(vec!["an".to_owned()], "995".to_owned(), String::new(), 8)
            .expect("decode locked jianpin");
        assert_eq!(locked_jp.candidates[0].text, "按需直连");
        let with_sep = session
            .decode_t9(Vec::new(), "26'98'9445426'".to_owned(), String::new(), 8)
            .expect("decode with separators");
        assert_eq!(with_sep.candidates[0].text, "按需直连");
        session.set_traditional_output(true);
        let trad = session
            .decode_t9(Vec::new(), "26989445426".to_owned(), String::new(), 8)
            .expect("decode traditional");
        assert_eq!(trad.candidates[0].text, "按需直連");
        let trad_meta = session
            .last_decode_meta
            .lock()
            .expect("meta lock")
            .get("按需直連")
            .copied();
        assert!(
            trad_meta.is_some_and(|m| m.is_personal),
            "Traditional display text must hit last_decode_meta with is_personal=true: {trad_meta:?}"
        );
    }

    #[test]
    fn batch2_remote_rerank_reorders_tail_when_top1_matches_and_neural_cliff_prunes_safely() {
        let local = vec![
            "喜欢深色调".to_owned(), // 0: local[0] (locked)
            "喜欢神色调".to_owned(), // 1: non-whole, non-full-cov, syl=5 -> MUST cliff-prune under neural
            "习惯深色调".to_owned(), // 2: full-coverage (5/5) -> MUST NEVER cliff-prune
            "深色调".to_owned(),     // 3: whole word -> MUST NEVER cliff-prune
            "自造词组".to_owned(),   // 4: personal -> MUST NEVER cliff-prune
            "你好".to_owned(),       // 5: syllables < 3 -> MUST NEVER cliff-prune
            "未知结构词".to_owned(), // 6: absent from meta_snapshot -> fail-closed, MUST NEVER cliff-prune
            "一关深色调".to_owned(), // 7: promoted by PC to #2
        ];
        let mut sent_base = HashMap::new();
        for i in 0..local.len() {
            sent_base.insert(i, -(i as f32) * 0.2);
        }
        let mut meta = HashMap::new();
        meta.insert(
            "喜欢深色调".to_owned(),
            CandidateStructMeta {
                is_whole: false,
                is_full_coverage: true,
                is_personal: false,
                is_t9: false,
                syllables: 5,
            },
        );
        meta.insert(
            "喜欢神色调".to_owned(),
            CandidateStructMeta {
                is_whole: false,
                is_full_coverage: false,
                is_personal: false,
                is_t9: true,
                syllables: 5,
            },
        );
        meta.insert(
            "习惯深色调".to_owned(),
            CandidateStructMeta {
                is_whole: false,
                is_full_coverage: true,
                is_personal: false,
                is_t9: false,
                syllables: 5,
            },
        );
        meta.insert(
            "深色调".to_owned(),
            CandidateStructMeta {
                is_whole: true,
                is_full_coverage: true,
                is_personal: false,
                is_t9: true,
                syllables: 3,
            },
        );
        meta.insert(
            "自造词组".to_owned(),
            CandidateStructMeta {
                is_whole: false,
                is_full_coverage: false,
                is_personal: true,
                is_t9: true,
                syllables: 4,
            },
        );
        meta.insert(
            "你好".to_owned(),
            CandidateStructMeta {
                is_whole: false,
                is_full_coverage: false,
                is_personal: false,
                is_t9: true,
                syllables: 2,
            },
        );
        meta.insert(
            "一关深色调".to_owned(),
            CandidateStructMeta {
                is_whole: false,
                is_full_coverage: true,
                is_personal: false,
                is_t9: true,
                syllables: 5,
            },
        );

        // Build scores where `local[0]` stays #1 (`nl = 0.0`), `一关深色调` has strong neural (`nl = -0.5`),
        // and indices 1..=6 all have a severe neural cliff (`nl = -6.0`, drop `6.0 >= 5.0`).
        let mk_score = |idx: usize, nl: f32| sent_base[&idx] + REMOTE_NEURAL_SCORE_WEIGHT * nl;
        let neural_resp = DetailedRankResponse {
            context_epoch: 1,
            generation: 1,
            model_id: "cnime-host-neural".to_owned(),
            model_version: "1".to_owned(),
            scored_candidates: vec![
                (0, local[0].clone(), mk_score(0, 0.0)),
                (7, local[7].clone(), mk_score(7, -0.5)),
                (2, local[2].clone(), mk_score(2, -6.0)),
                (3, local[3].clone(), mk_score(3, -6.0)),
                (4, local[4].clone(), mk_score(4, -6.0)),
                (5, local[5].clone(), mk_score(5, -6.0)),
                (6, local[6].clone(), mk_score(6, -6.0)),
                (1, local[1].clone(), mk_score(1, -6.0)),
            ],
        };

        let fused = MobileImeSession::fuse_remote_detailed_stable(
            &local,
            &sent_base,
            false,
            &neural_resp,
            &meta,
            18,
            1,
            1,
            false, // allow_top1_replace = false -> lock local[0]
        );
        assert!(fused.locked_first);
        assert!(fused.used_remote);
        // 1) local[0] stays locked with NO `pc` badge since remote[0] == local[0].
        assert_eq!(fused.candidates[0].text, "喜欢深色调");
        assert!(!fused.candidates[0].from_remote);
        assert!(!fused.candidates[0].is_low_confidence);
        assert!(fused.candidates[0].tag.is_empty());
        // 2) #2.. IS reordered by PC even when remote[0] == local[0]: `一关深色调` moves to #2!
        assert_eq!(fused.candidates[1].text, "一关深色调");
        assert!(!fused.candidates[1].is_low_confidence);
        // 3) ONLY the confirmed non-whole, non-full-cov, non-personal syl>=3 fragment is
        //    losslessly soft-folded to the tail with `is_low_confidence == true`.
        let high_texts: Vec<&str> = fused
            .candidates
            .iter()
            .filter(|c| !c.is_low_confidence)
            .map(|c| c.text.as_str())
            .collect();
        let low_texts: Vec<&str> = fused
            .candidates
            .iter()
            .filter(|c| c.is_low_confidence)
            .map(|c| c.text.as_str())
            .collect();
        assert_eq!(fused.candidates.len(), local.len(), "soft-folding must be 100% lossless");
        assert_eq!(
            low_texts,
            vec!["喜欢神色调"],
            "severe neural-cliff fragment must be soft-folded under cnime-host-neural: high={high_texts:?} low={low_texts:?}"
        );
        // 4) ALL protected categories MUST remain high-confidence even with -6.0 neural drop!
        for protected in ["习惯深色调", "深色调", "自造词组", "你好", "未知结构词"] {
            assert!(
                high_texts.contains(&protected),
                "protected candidate '{protected}' was wrongly soft-folded: high={high_texts:?}"
            );
        }

        // 5) Under `cnime-host-lm` or `cnime-host-base`, NO cliff soft-folding may ever happen.
        for non_neural_id in ["cnime-host-lm", "cnime-host-base"] {
            let mut non_neural_resp = neural_resp.clone();
            non_neural_resp.model_id = non_neural_id.to_owned();
            let non_neural_fused = MobileImeSession::fuse_remote_detailed_stable(
                &local,
                &sent_base,
                false,
                &non_neural_resp,
                &meta,
                18,
                1,
                1,
                false,
            );
            assert!(
                non_neural_fused
                    .candidates
                    .iter()
                    .all(|c| !c.is_low_confidence),
                "model_id '{non_neural_id}' must NEVER trigger neural cliff soft-folding"
            );
            assert_eq!(
                non_neural_fused.candidates[1].text, "一关深色调",
                "model_id '{non_neural_id}' must still reorder #2.. by PC score"
            );
        }

        // 6) Cross-length T9 pool: a shorter 3-char candidate (`nl = -10.0`) must NEVER falsely
        //    soft-fold a valid 5-char non-full-coverage candidate (`nl = -16.0`), while a true
        //    same-length cliff (`nl = -22.5`, drop `6.5 >= 5.0`) and a lone overlong garbage
        //    fragment (`len=6`, `nl = -28.0`, per-char scaled drop `8.0 >= 5.0`) ARE soft-folded.
        let cross_local = vec![
            "短三字".to_owned(),       // 0: len=3, nl=-10.0 (-3.33/char)
            "合法五字句".to_owned(),   // 1: len=5, nl=-16.0 (-3.20/char) -> MUST survive!
            "碎拼五字错".to_owned(),   // 2: len=5, nl=-22.5 (same-len drop=6.5) -> MUST soft-fold!
            "离谱六字碎拼".to_owned(), // 3: len=6, nl=-28.0 (lone len=6, norm drop=8.8) -> MUST soft-fold!
        ];
        let mut cross_sent = HashMap::new();
        let mut cross_meta = HashMap::new();
        for (i, t) in cross_local.iter().enumerate() {
            cross_sent.insert(i, -(i as f32));
            cross_meta.insert(
                t.clone(),
                CandidateStructMeta {
                    is_whole: false,
                    is_full_coverage: false,
                    is_personal: false,
                    is_t9: true,
                    syllables: t.chars().count(),
                },
            );
        }
        let mk_cross = |idx: usize, nl: f32| cross_sent[&idx] + REMOTE_NEURAL_SCORE_WEIGHT * nl;
        let cross_resp = DetailedRankResponse {
            context_epoch: 2,
            generation: 2,
            model_id: "cnime-host-neural".to_owned(),
            model_version: "1".to_owned(),
            scored_candidates: vec![
                (0, cross_local[0].clone(), mk_cross(0, -10.0)),
                (1, cross_local[1].clone(), mk_cross(1, -16.0)),
                (2, cross_local[2].clone(), mk_cross(2, -22.5)),
                (3, cross_local[3].clone(), mk_cross(3, -28.0)),
            ],
        };
        let cross_fused = MobileImeSession::fuse_remote_detailed_stable(
            &cross_local,
            &cross_sent,
            false,
            &cross_resp,
            &cross_meta,
            15,
            2,
            2,
            false,
        );
        let cross_high: Vec<&str> = cross_fused
            .candidates
            .iter()
            .filter(|c| !c.is_low_confidence)
            .map(|c| c.text.as_str())
            .collect();
        let cross_low: Vec<&str> = cross_fused
            .candidates
            .iter()
            .filter(|c| c.is_low_confidence)
            .map(|c| c.text.as_str())
            .collect();
        assert_eq!(cross_high, vec!["短三字", "合法五字句"]);
        assert_eq!(cross_low, vec!["碎拼五字错", "离谱六字碎拼"]);

        // 7) Locked personal `#1` outlier (`scores = [35.0, -6.7, -7.5, -8.9]`) must NOT crush
        //    `#2..` base scores to flat `-8.0` when `allow_top1_replace == false`.
        let session = MobileImeSession::new(RunMode::SmartCollaborative).expect("session");
        let outlier_cands = vec![
            "按需直连".to_owned(),
            "按需之间".to_owned(),
            "暗物质见".to_owned(),
            "薄雾之间".to_owned(),
        ];
        let outlier_scores = [35.0_f32, -6.7, -7.5, -8.9];
        let prepared = session
            .prepare_remote_rank_request_detailed(
                InputFieldClass::Normal,
                1,
                1,
                "an xu zhi lian".to_owned(),
                String::new(),
                outlier_cands,
                Some(&outlier_scores),
                false,
            )
            .expect("prepare")
            .expect("req");
        let sent = &prepared.sent_base_scores;
        assert!((sent[&0] - 0.0).abs() < 1e-5, "locked #1 stays 0.0: {sent:?}");
        assert!((sent[&1] - 0.0).abs() < 1e-5, "#2 anchored at 0.0: {sent:?}");
        assert!((sent[&2] - -0.8).abs() < 1e-4, "#3 preserves -0.8 margin: {sent:?}");
        assert!((sent[&3] - -2.2).abs() < 1e-4, "#4 preserves -2.2 margin: {sent:?}");

        // 8) Conservative metadata merge never downgrades protection on S2T surface collisions.
        let mut s2t_meta = HashMap::new();
        insert_meta_conservatively(
            &mut s2t_meta,
            "後來".to_owned(),
            CandidateStructMeta {
                is_whole: true,
                is_full_coverage: true,
                is_personal: false,
                is_t9: true,
                syllables: 2,
            },
        );
        insert_meta_conservatively(
            &mut s2t_meta,
            "後來".to_owned(),
            CandidateStructMeta {
                is_whole: false,
                is_full_coverage: false,
                is_personal: false,
                is_t9: false,
                syllables: 4,
            },
        );
        let kept = s2t_meta["後來"];
        assert!(kept.is_whole && kept.is_full_coverage && !kept.is_t9 && kept.syllables == 2);
    }

    #[test]
    fn track_a2_dual_nat_prflx_learns_symmetric_pc_port_and_drops_forged_cnhp() {
        use std::sync::atomic::AtomicUsize;
        use tokio::io::AsyncWriteExt as _;

        let sk = ime_p2p_quic::ClientSigningKey::generate("ck-a2-prflx").unwrap();
        let mob_id = MlDsa87Identity::generate().unwrap();
        let pc_id = MlDsa87Identity::generate().unwrap();
        let mob_uuid = [0x01; 16];
        let pc_uuid = [0xA2; 16];
        let token = [0xA2; DEVICE_TOKEN_BYTES];
        let lan_key = [0x5A_u8; LAN_DISCOVERY_KEY_BYTES];
        let wrong_key = [0x99_u8; LAN_DISCOVERY_KEY_BYTES];
        let passport = test_make_passport("a2prflx", now_unix_secs() + 86_400 * 10);

        let rt = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()
            .unwrap();

        // Real PC QUIC server behind simulated Symmetric NAT.
        let pc_server = {
            let _g = rt.enter();
            ime_p2p_quic::P2pServer::bind(
                SocketAddr::from((Ipv4Addr::LOCALHOST, 0)),
                &pc_id,
                TrustPolicy::PinnedPubkeys(vec![mob_id.public_key_array()]),
            )
            .unwrap()
        };
        let pc_real_addr = pc_server.local_addr().unwrap();

        let pc_task = rt.spawn(async move {
            if let Ok(Ok(Some(conn))) =
                tokio::time::timeout(Duration::from_secs(5), pc_server.accept()).await
            {
                if let Ok(Ok((mut send, mut recv))) =
                    tokio::time::timeout(Duration::from_secs(2), conn.accept_bi()).await
                {
                    if let Ok(env) =
                        read_envelope_frame(&mut recv, ime_p2p_quic::MAX_PROBE_ENVELOPE_BYTES).await
                    {
                        if env.kind == ime_p2p_quic::PROBE_PING_KIND {
                            let ping: ime_p2p_quic::ProbePingV1 =
                                serde_json::from_str(&env.body).unwrap();
                            let pong = ime_p2p_quic::ProbePongV1 {
                                client_ts_us: ping.client_ts_us,
                                device_name: "Symmetric-NAT-PC".to_owned(),
                                infer_benchmark_ms: 4,
                                on_ac_power: true,
                                has_neural: true,
                                clipboard_sync_enabled: false,
                                max_rank_candidate_chars: Some(MAX_RANK_CANDIDATE_CHARS as u8),
                            };
                            let reply = SyncEnvelope {
                                kind: ime_p2p_quic::PROBE_PONG_KIND.to_owned(),
                                revision: 1,
                                body: serde_json::to_string(&pong).unwrap(),
                            };
                            let _ = write_envelope_frame_with_limit(
                                &mut send,
                                &reply,
                                ime_p2p_quic::MAX_PROBE_ENVELOPE_BYTES,
                            )
                            .await;
                            let _ = send.finish();
                        }
                    }
                }
                let _ = tokio::time::timeout(Duration::from_secs(3), conn.closed()).await;
            }
            pc_server.close();
        });

        // Two loopback STUN responders echoing Phone's identical UDP source port -> Phone = Cone NAT.
        let stun_sock1 = rt.block_on(tokio::net::UdpSocket::bind("127.0.0.1:0")).unwrap();
        let stun_sock2 = rt.block_on(tokio::net::UdpSocket::bind("127.0.0.1:0")).unwrap();
        let stun_addr1 = stun_sock1.local_addr().unwrap();
        let stun_addr2 = stun_sock2.local_addr().unwrap();
        let (stop_tx, stop_rx) = tokio::sync::watch::channel(false);
        let spawn_stun = |sock: tokio::net::UdpSocket, mut stop: tokio::sync::watch::Receiver<bool>| {
            rt.spawn(async move {
                let mut buf = [0_u8; 64];
                loop {
                    tokio::select! {
                        _ = stop.changed() => break,
                        Ok((n, from)) = sock.recv_from(&mut buf) => {
                            if n == ime_p2p_quic::STUN_REQ_BYTES {
                                let mut tx_id = [0_u8; 16];
                                tx_id.copy_from_slice(&buf[8..24]);
                                let resp = ime_p2p_quic::encode_probe_response(from, tx_id);
                                let _ = sock.send_to(&resp, from).await;
                            }
                        }
                    }
                }
            })
        };
        let stun_task1 = spawn_stun(stun_sock1, stop_rx.clone());
        let stun_task2 = spawn_stun(stun_sock2, stop_rx.clone());

        // Blackhole UDP socket representing the PC's STALE Symmetric-NAT STUN mapping (unreachable!).
        let stale_pc_stun_sock = rt.block_on(tokio::net::UdpSocket::bind("127.0.0.1:0")).unwrap();
        let stale_pc_stun_addr = stale_pc_stun_sock.local_addr().unwrap();

        // Attacker socket that sends forged CNHP v1 + forged CNHP v2 and checks if Phone ever dials it.
        let attacker_sock = rt.block_on(tokio::net::UdpSocket::bind("127.0.0.1:0")).unwrap();
        let attacker_received = Arc::new(AtomicUsize::new(0));
        let attacker_received_bg = Arc::clone(&attacker_received);

        // Channel delivering Phone's public_ipv4 from mock /punch to the Symmetric NAT simulator.
        let (punch_notify_tx, mut punch_notify_rx) = tokio::sync::mpsc::channel::<SocketAddr>(4);
        let punch_hits = Arc::new(AtomicUsize::new(0));
        let punch_hits_bg = Arc::clone(&punch_hits);
        let relay_open_hits = Arc::new(AtomicUsize::new(0));
        let relay_open_hits_bg = Arc::clone(&relay_open_hits);

        // Mock cloud node: serves POST /punch and counts any unexpected /relay/open.
        let listener = rt.block_on(tokio::net::TcpListener::bind("127.0.0.1:0")).unwrap();
        let node_url = format!("http://{}", listener.local_addr().unwrap());
        let hub_task = rt.spawn({
            let mut stop_rx = stop_rx.clone();
            async move {
                loop {
                    tokio::select! {
                        _ = stop_rx.changed() => break,
                        Ok((mut stream, _)) = listener.accept() => {
                            let punch_tx = punch_notify_tx.clone();
                            let p_hits = Arc::clone(&punch_hits_bg);
                            let r_hits = Arc::clone(&relay_open_hits_bg);
                            tokio::spawn(async move {
                                let (hdrs, body) = read_async_http_headers(&mut stream).await;
                                if hdrs.contains("/api/v1/ime/punch") {
                                    p_hits.fetch_add(1, Ordering::AcqRel);
                                    if let Ok(v) = serde_json::from_slice::<serde_json::Value>(&body) {
                                        assert_eq!(v["nat_type"].as_str(), Some("cone"));
                                        if let Some(sa) = v["stun_ipv4"]
                                            .as_str()
                                            .and_then(|s| s.parse::<SocketAddr>().ok())
                                        {
                                            let _ = punch_tx.send(sa).await;
                                        }
                                    }
                                    let resp_body = r#"{"delivered":true,"target_nat_type":"symmetric"}"#;
                                    let resp = format!(
                                        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{resp_body}",
                                        resp_body.len()
                                    );
                                    let _ = stream.write_all(resp.as_bytes()).await;
                                } else if hdrs.contains("/api/v1/ime/relay/open") {
                                    r_hits.fetch_add(1, Ordering::AcqRel);
                                    let resp = "HTTP/1.1 503 Service Unavailable\r\nContent-Length: 0\r\nConnection: close\r\n\r\n";
                                    let _ = stream.write_all(resp.as_bytes()).await;
                                }
                            });
                        }
                    }
                }
            }
        });

        // Symmetric NAT simulator + attacker task triggered when /punch arrives.
        let sym_proxy_task = rt.spawn({
            let mut stop_rx = stop_rx.clone();
            async move {
                let mob_v4_opt = tokio::select! {
                    _ = stop_rx.changed() => None,
                    v = punch_notify_rx.recv() => v,
                };
                let Some(mob_v4) = mob_v4_opt else {
                    return;
                };
                // 1) Attacker sends forged CNHP v1 and forged CNHP v2 (wrong key & swapped IDs).
                let forged_v1 = ime_p2p_quic::encode_punch_packet();
                let now_s = now_unix_secs() as u64;
                let forged_v2_wrong_key =
                    ime_p2p_quic::encode_punch_packet_v2(&wrong_key, &pc_uuid, &mob_uuid, now_s);
                let forged_v2_wrong_sender =
                    ime_p2p_quic::encode_punch_packet_v2(&lan_key, &[0xFF; 16], &mob_uuid, now_s);
                let _ = attacker_sock.send_to(&forged_v1, mob_v4).await;
                let _ = attacker_sock.send_to(&forged_v2_wrong_key, mob_v4).await;
                let _ = attacker_sock.send_to(&forged_v2_wrong_sender, mob_v4).await;

                // Spawn background sniffer on attacker_sock to prove Phone NEVER dials forged sender.
                let mut stop_att = stop_rx.clone();
                let att_task = tokio::spawn(async move {
                    let mut abuf = [0_u8; 2048];
                    loop {
                        tokio::select! {
                            _ = stop_att.changed() => break,
                            Ok((n, _)) = attacker_sock.recv_from(&mut abuf) => {
                                if n > 0 {
                                    attacker_received_bg.fetch_add(1, Ordering::AcqRel);
                                }
                            }
                        }
                    }
                });

                tokio::time::sleep(Duration::from_millis(15)).await;

                // 2) PC's Symmetric NAT allocates a BRAND NEW ephemeral port (`sym_out != stale_pc_stun_addr`)
                //    to reach Phone's Cone NAT, sends authenticated CNHP v2, and forwards QUIC bidirectionally!
                let sym_out = tokio::net::UdpSocket::bind("127.0.0.1:0").await.unwrap();
                let sym_in = tokio::net::UdpSocket::bind("127.0.0.1:0").await.unwrap();
                assert_ne!(sym_out.local_addr().unwrap(), stale_pc_stun_addr);
                let valid_v2 =
                    ime_p2p_quic::encode_punch_packet_v2(&lan_key, &pc_uuid, &mob_uuid, now_s);
                let _ = sym_out.send_to(&valid_v2, mob_v4).await;

                let mut buf_m = [0_u8; 2048];
                let mut buf_p = [0_u8; 2048];
                loop {
                    tokio::select! {
                        _ = stop_rx.changed() => break,
                        Ok((n, _)) = sym_out.recv_from(&mut buf_m) => {
                            let _ = sym_in.send_to(&buf_m[..n], pc_real_addr).await;
                        }
                        Ok((n, _)) = sym_in.recv_from(&mut buf_p) => {
                            let _ = sym_out.send_to(&buf_p[..n], mob_v4).await;
                        }
                    }
                }
                att_task.abort();
            }
        });

        let mut blob = DeviceCredentialsBlob::new_unlinked(mob_uuid, &mob_id);
        blob.hub_base_url = node_url.clone();
        blob.device_token = Some(token);
        blob.lan_discovery_key = Some(lan_key);
        blob.trusted_peers
            .push(make_relay_test_peer(pc_uuid, "Symmetric-NAT-PC", &pc_id, true));

        let session = MobileImeSession::new(RunMode::SmartCollaborative).unwrap();
        session
            .configure_p2p_peer(blob.to_json_bytes().unwrap(), String::new())
            .unwrap();
        {
            let mut slot = session.p2p.lock().unwrap();
            let st = slot.as_mut().unwrap();
            test_seed_cloud_state(st, &sk, &node_url, &passport);
            st.cached_cloud_peers = Some((
                Instant::now(),
                vec![make_relay_test_entry(
                    pc_uuid,
                    "Symmetric-NAT-PC",
                    true,
                    true,
                    Vec::new(),
                    Vec::new(),
                    Some(stale_pc_stun_addr.to_string()),
                    NatType::Symmetric,
                    &node_url,
                )],
            ));
            let _conn = st
                .elect_and_connect_with_stun(true, Some(vec![stun_addr1, stun_addr2]))
                .expect("prflx direct STUN must succeed against Symmetric NAT PC");
            let info = st.active_peer.clone().expect("active peer");
            assert_eq!(info.channel, "STUN");
            assert!(!info.is_lan);
            assert_eq!(info.device_name, "Symmetric-NAT-PC");
            assert_eq!(st.last_nat_type, NatType::Cone);
            assert!(st.active_relay.is_none());
        }

        assert_eq!(punch_hits.load(Ordering::Acquire), 1);
        assert_eq!(
            relay_open_hits.load(Ordering::Acquire),
            0,
            "direct prflx STUN winner must beat 400ms relay window with zero /relay/open calls"
        );
        assert_eq!(
            attacker_received.load(Ordering::Acquire),
            0,
            "forged CNHP v1/v2 attacker must NEVER be dialed as a prflx candidate"
        );

        session.sleep_p2p();
        drop(session);
        drop(stale_pc_stun_sock);
        let _ = stop_tx.send(true);
        rt.block_on(async {
            let _ = tokio::time::timeout(Duration::from_secs(2), sym_proxy_task).await;
            let _ = tokio::time::timeout(Duration::from_secs(2), pc_task).await;
            let _ = tokio::time::timeout(Duration::from_secs(2), hub_task).await;
            let _ = tokio::time::timeout(Duration::from_secs(2), stun_task1).await;
            let _ = tokio::time::timeout(Duration::from_secs(2), stun_task2).await;
        });
        drop(rt);
    }

    #[test]
    fn track_a1_ipv6_stateful_firewall_bidirectional_punch_works_without_stun_v4() {
        use std::sync::atomic::AtomicUsize;
        use tokio::io::AsyncWriteExt as _;

        // Skip gracefully only if host kernel disables IPv6 loopback entirely.
        if std::net::UdpSocket::bind("[::1]:0").is_err() {
            return;
        }

        let sk = ime_p2p_quic::ClientSigningKey::generate("ck-a1-v6").unwrap();
        let mob_id = MlDsa87Identity::generate().unwrap();
        let pc_id = MlDsa87Identity::generate().unwrap();
        let mob_uuid = [0x01; 16];
        let pc_uuid = [0xA1; 16];
        let token = [0xA1; DEVICE_TOKEN_BYTES];
        let lan_key = [0x6B_u8; LAN_DISCOVERY_KEY_BYTES];
        let passport = test_make_passport("a1v6", now_unix_secs() + 86_400 * 10);

        let rt = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()
            .unwrap();

        let pc_server = {
            let _g = rt.enter();
            ime_p2p_quic::P2pServer::bind(
                SocketAddr::from((Ipv6Addr::LOCALHOST, 0)),
                &pc_id,
                TrustPolicy::PinnedPubkeys(vec![mob_id.public_key_array()]),
            )
            .unwrap()
        };
        let pc_v6_real = pc_server.local_addr().unwrap();
        let pc_task = rt.spawn(async move {
            if let Ok(Ok(Some(conn))) =
                tokio::time::timeout(Duration::from_secs(5), pc_server.accept()).await
            {
                if let Ok(Ok((mut send, mut recv))) =
                    tokio::time::timeout(Duration::from_secs(2), conn.accept_bi()).await
                {
                    if let Ok(env) =
                        read_envelope_frame(&mut recv, ime_p2p_quic::MAX_PROBE_ENVELOPE_BYTES).await
                    {
                        if env.kind == ime_p2p_quic::PROBE_PING_KIND {
                            let ping: ime_p2p_quic::ProbePingV1 =
                                serde_json::from_str(&env.body).unwrap();
                            let pong = ime_p2p_quic::ProbePongV1 {
                                client_ts_us: ping.client_ts_us,
                                device_name: "IPv6-Firewalled-PC".to_owned(),
                                infer_benchmark_ms: 3,
                                on_ac_power: true,
                                has_neural: true,
                                clipboard_sync_enabled: false,
                                max_rank_candidate_chars: Some(MAX_RANK_CANDIDATE_CHARS as u8),
                            };
                            let reply = SyncEnvelope {
                                kind: ime_p2p_quic::PROBE_PONG_KIND.to_owned(),
                                revision: 1,
                                body: serde_json::to_string(&pong).unwrap(),
                            };
                            let _ = write_envelope_frame_with_limit(
                                &mut send,
                                &reply,
                                ime_p2p_quic::MAX_PROBE_ENVELOPE_BYTES,
                            )
                            .await;
                            let _ = send.finish();
                        }
                    }
                }
                let _ = tokio::time::timeout(Duration::from_secs(3), conn.closed()).await;
            }
            pc_server.close();
        });

        // Stateful IPv6 firewall proxy: drops ALL unsolicited inbound packets until PC sends an
        // outbound CNHP v2 pinhole packet triggered by `/punch` carrying Phone's `ipv6_addrs`!
        let fw_ext = rt.block_on(tokio::net::UdpSocket::bind("[::1]:0")).unwrap();
        let fw_int = rt.block_on(tokio::net::UdpSocket::bind("[::1]:0")).unwrap();
        let fw_public_v6 = fw_ext.local_addr().unwrap();
        let (stop_tx, stop_rx) = tokio::sync::watch::channel(false);
        let (v6_punch_tx, mut v6_punch_rx) = tokio::sync::mpsc::channel::<SocketAddr>(4);
        let fw_pinhole_opened = Arc::new(AtomicBool::new(false));
        let fw_pinhole_opened_bg = Arc::clone(&fw_pinhole_opened);

        let fw_task = rt.spawn({
            let mut stop_rx = stop_rx.clone();
            async move {
                let mut allowed_peer: Option<SocketAddr> = None;
                let mut buf_e = [0_u8; 2048];
                let mut buf_i = [0_u8; 2048];
                loop {
                    tokio::select! {
                        _ = stop_rx.changed() => break,
                        Some(mob_v6) = v6_punch_rx.recv() => {
                            // PC received `/punch` with Phone's `my_v6`: send outbound CNHP v2
                            // which opens the stateful firewall pinhole for `mob_v6`!
                            allowed_peer = Some(mob_v6);
                            fw_pinhole_opened_bg.store(true, Ordering::Release);
                            let pkt = ime_p2p_quic::encode_punch_packet_v2(
                                &lan_key,
                                &pc_uuid,
                                &mob_uuid,
                                now_unix_secs() as u64,
                            );
                            let _ = fw_ext.send_to(&pkt, mob_v6).await;
                        }
                        Ok((n, from)) = fw_ext.recv_from(&mut buf_e) => {
                            if allowed_peer == Some(from) {
                                let _ = fw_int.send_to(&buf_e[..n], pc_v6_real).await;
                            }
                            // Unsolicited inbound from non-allowed peer is silently dropped!
                        }
                        Ok((n, _)) = fw_int.recv_from(&mut buf_i) => {
                            if let Some(peer) = allowed_peer {
                                let _ = fw_ext.send_to(&buf_i[..n], peer).await;
                            }
                        }
                    }
                }
            }
        });

        let punch_hits = Arc::new(AtomicUsize::new(0));
        let punch_hits_bg = Arc::clone(&punch_hits);
        let relay_open_hits = Arc::new(AtomicUsize::new(0));
        let relay_open_hits_bg = Arc::clone(&relay_open_hits);
        let saw_v6_without_v4 = Arc::new(AtomicBool::new(false));
        let saw_v6_without_v4_bg = Arc::clone(&saw_v6_without_v4);

        let listener = rt.block_on(tokio::net::TcpListener::bind("127.0.0.1:0")).unwrap();
        let node_url = format!("http://{}", listener.local_addr().unwrap());
        let hub_task = rt.spawn({
            let mut stop_rx = stop_rx.clone();
            async move {
                loop {
                    tokio::select! {
                        _ = stop_rx.changed() => break,
                        Ok((mut stream, _)) = listener.accept() => {
                            let tx = v6_punch_tx.clone();
                            let p_hits = Arc::clone(&punch_hits_bg);
                            let r_hits = Arc::clone(&relay_open_hits_bg);
                            let saw_flag = Arc::clone(&saw_v6_without_v4_bg);
                            tokio::spawn(async move {
                                let (hdrs, body) = read_async_http_headers(&mut stream).await;
                                if hdrs.contains("/api/v1/ime/punch") {
                                    p_hits.fetch_add(1, Ordering::AcqRel);
                                    if let Ok(v) = serde_json::from_slice::<serde_json::Value>(&body) {
                                        let has_v4 = v["stun_ipv4"]
                                            .as_str()
                                            .is_some_and(|s| !s.is_empty());
                                        if let Some(v6_arr) = v["ipv6_addrs"].as_array() {
                                            for item in v6_arr {
                                                if let Some(sa) = item
                                                    .as_str()
                                                    .and_then(|s| s.parse::<SocketAddr>().ok())
                                                {
                                                    if sa.is_ipv6() && !has_v4 {
                                                        saw_flag.store(true, Ordering::Release);
                                                        let _ = tx.send(sa).await;
                                                        break;
                                                    }
                                                }
                                            }
                                        }
                                    }
                                    let resp_body = r#"{"delivered":true,"target_nat_type":"unknown"}"#;
                                    let resp = format!(
                                        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{resp_body}",
                                        resp_body.len()
                                    );
                                    let _ = stream.write_all(resp.as_bytes()).await;
                                } else if hdrs.contains("/api/v1/ime/relay/open") {
                                    r_hits.fetch_add(1, Ordering::AcqRel);
                                    let resp = "HTTP/1.1 503 Service Unavailable\r\nContent-Length: 0\r\nConnection: close\r\n\r\n";
                                    let _ = stream.write_all(resp.as_bytes()).await;
                                }
                            });
                        }
                    }
                }
            }
        });

        let mut blob = DeviceCredentialsBlob::new_unlinked(mob_uuid, &mob_id);
        blob.hub_base_url = node_url.clone();
        blob.device_token = Some(token);
        blob.lan_discovery_key = Some(lan_key);
        blob.trusted_peers
            .push(make_relay_test_peer(pc_uuid, "IPv6-Firewalled-PC", &pc_id, true));

        let session = MobileImeSession::new(RunMode::SmartCollaborative).unwrap();
        session
            .configure_p2p_peer(blob.to_json_bytes().unwrap(), String::new())
            .unwrap();
        {
            let mut slot = session.p2p.lock().unwrap();
            let st = slot.as_mut().unwrap();
            assert!(
                st.client_v6.is_some(),
                "IPv6 QUIC client must be available when [::1] binds"
            );
            test_seed_cloud_state(st, &sk, &node_url, &passport);
            // Explicitly `stun_ipv4 = None` to prove Track A-1 IPv6 `/punch` is 100% decoupled from `stun_v4`!
            st.cached_cloud_peers = Some((
                Instant::now(),
                vec![make_relay_test_entry(
                    pc_uuid,
                    "IPv6-Firewalled-PC",
                    true,
                    true,
                    Vec::new(),
                    vec![fw_public_v6.to_string()],
                    None,
                    NatType::Unknown,
                    &node_url,
                )],
            ));
            let _conn = st
                .elect_and_connect(true)
                .expect("bidirectional IPv6 punch must open stateful firewall and connect");
            let info = st.active_peer.clone().expect("active peer");
            assert_eq!(info.channel, "IPv6");
            assert!(!info.is_lan);
            assert_eq!(info.device_name, "IPv6-Firewalled-PC");
            assert!(st.active_relay.is_none());
        }

        assert_eq!(punch_hits.load(Ordering::Acquire), 1);
        assert!(
            saw_v6_without_v4.load(Ordering::Acquire),
            "Track A-1 /punch must carry my_v6 without requiring stun_v4"
        );
        assert!(fw_pinhole_opened.load(Ordering::Acquire));
        assert_eq!(relay_open_hits.load(Ordering::Acquire), 0);

        session.sleep_p2p();
        drop(session);
        let _ = stop_tx.send(true);
        rt.block_on(async {
            let _ = tokio::time::timeout(Duration::from_secs(2), fw_task).await;
            let _ = tokio::time::timeout(Duration::from_secs(2), pc_task).await;
            let _ = tokio::time::timeout(Duration::from_secs(2), hub_task).await;
        });
        drop(rt);
    }

    #[test]
    fn track_a2_double_symmetric_and_blocked_nat_skip_ipv4_punch_and_cut_to_relay_under_50ms() {
        use std::sync::atomic::AtomicUsize;
        use tokio::io::AsyncWriteExt as _;

        let sk = ime_p2p_quic::ClientSigningKey::generate("ck-a2-skip").unwrap();
        let mob_id = MlDsa87Identity::generate().unwrap();
        let pc_id = MlDsa87Identity::generate().unwrap();
        let pc_uuid = [0xA3; 16];
        let token = [0xA3; DEVICE_TOKEN_BYTES];
        let passport = test_make_passport("a2skip", now_unix_secs() + 86_400 * 10);

        let rt = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()
            .unwrap();

        // Two STUN responders returning DIFFERENT mapped ports -> Phone classified as Symmetric!
        let stun_sock1 = rt.block_on(tokio::net::UdpSocket::bind("127.0.0.1:0")).unwrap();
        let stun_sock2 = rt.block_on(tokio::net::UdpSocket::bind("127.0.0.1:0")).unwrap();
        let stun_addr1 = stun_sock1.local_addr().unwrap();
        let stun_addr2 = stun_sock2.local_addr().unwrap();
        let (stop_tx, stop_rx) = tokio::sync::watch::channel(false);
        let spawn_fake_sym_stun =
            |sock: tokio::net::UdpSocket, mapped_port: u16, mut stop: tokio::sync::watch::Receiver<bool>| {
                rt.spawn(async move {
                    let mut buf = [0_u8; 64];
                    loop {
                        tokio::select! {
                            _ = stop.changed() => break,
                            Ok((n, from)) = sock.recv_from(&mut buf) => {
                                if n == ime_p2p_quic::STUN_REQ_BYTES {
                                    let mut tx_id = [0_u8; 16];
                                    tx_id.copy_from_slice(&buf[8..24]);
                                    let mapped = SocketAddr::new(
                                        IpAddr::V4(Ipv4Addr::new(198, 51, 100, 10)),
                                        mapped_port,
                                    );
                                    let resp = ime_p2p_quic::encode_probe_response(mapped, tx_id);
                                    let _ = sock.send_to(&resp, from).await;
                                }
                            }
                        }
                    }
                })
            };
        let s1_task = spawn_fake_sym_stun(stun_sock1, 41001, stop_rx.clone());
        let s2_task = spawn_fake_sym_stun(stun_sock2, 41002, stop_rx.clone());

        let punch_hits = Arc::new(AtomicUsize::new(0));
        let relay_open_hits = Arc::new(AtomicUsize::new(0));
        let relay_open_at: Arc<Mutex<Option<Instant>>> = Arc::new(Mutex::new(None));
        let punch_hits_bg = Arc::clone(&punch_hits);
        let relay_open_hits_bg = Arc::clone(&relay_open_hits);
        let relay_open_at_bg = Arc::clone(&relay_open_at);

        let listener = rt.block_on(tokio::net::TcpListener::bind("127.0.0.1:0")).unwrap();
        let node_url = format!("http://{}", listener.local_addr().unwrap());
        let hub_task = rt.spawn({
            let mut stop_rx = stop_rx.clone();
            async move {
                loop {
                    tokio::select! {
                        _ = stop_rx.changed() => break,
                        Ok((mut stream, _)) = listener.accept() => {
                            let p_hits = Arc::clone(&punch_hits_bg);
                            let r_hits = Arc::clone(&relay_open_hits_bg);
                            let r_at = Arc::clone(&relay_open_at_bg);
                            tokio::spawn(async move {
                                let (hdrs, _) = read_async_http_headers(&mut stream).await;
                                if hdrs.contains("/api/v1/ime/punch") {
                                    p_hits.fetch_add(1, Ordering::AcqRel);
                                    let resp = "HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\n{}";
                                    let _ = stream.write_all(resp.as_bytes()).await;
                                } else if hdrs.contains("/api/v1/ime/relay/open") {
                                    r_hits.fetch_add(1, Ordering::AcqRel);
                                    *r_at.lock().unwrap() = Some(Instant::now());
                                    // Return 503 immediately so dial finishes cleanly right after measuring timing.
                                    let resp = "HTTP/1.1 503 Service Unavailable\r\nContent-Length: 0\r\nConnection: close\r\n\r\n";
                                    let _ = stream.write_all(resp.as_bytes()).await;
                                }
                            });
                        }
                    }
                }
            }
        });

        let dead_v4 = std::net::UdpSocket::bind("127.0.0.1:0")
            .unwrap()
            .local_addr()
            .unwrap();
        let mut blob = DeviceCredentialsBlob::new_unlinked([0x01; 16], &mob_id);
        blob.hub_base_url = node_url.clone();
        blob.device_token = Some(token);
        blob.trusted_peers
            .push(make_relay_test_peer(pc_uuid, "Sym-PC", &pc_id, true));

        let session = MobileImeSession::new(RunMode::SmartCollaborative).unwrap();
        session
            .configure_p2p_peer(blob.to_json_bytes().unwrap(), String::new())
            .unwrap();

        // Case 1: Live dual-IP STUN classifies Phone as Symmetric + PC Symmetric -> 0 /punch, immediate /relay/open.
        {
            let mut slot = session.p2p.lock().unwrap();
            let st = slot.as_mut().unwrap();
            test_seed_cloud_state(st, &sk, &node_url, &passport);
            st.cached_cloud_peers = Some((
                Instant::now(),
                vec![make_relay_test_entry(
                    pc_uuid,
                    "Sym-PC",
                    true,
                    true,
                    Vec::new(),
                    Vec::new(),
                    Some(dead_v4.to_string()),
                    NatType::Symmetric,
                    &node_url,
                )],
            ));
            let t0 = Instant::now();
            let _ = st.elect_and_connect_with_stun(true, Some(vec![stun_addr1, stun_addr2]));
            let hit_ts = relay_open_at
                .lock()
                .unwrap()
                .take()
                .expect("/relay/open must be called");
            assert_eq!(st.last_nat_type, NatType::Symmetric);
            assert_eq!(
                punch_hits.load(Ordering::Acquire),
                0,
                "double-symmetric MUST skip Tier-3 IPv4 /punch"
            );
            assert_eq!(relay_open_hits.load(Ordering::Acquire), 1);
            assert!(
                hit_ts.saturating_duration_since(t0) < Duration::from_millis(250),
                "double-symmetric should cut over to /relay/open immediately after STUN, took {:?}",
                hit_ts.saturating_duration_since(t0)
            );
        }

        // Case 2: Cached Phone Symmetric + PC Symmetric (no LAN/IPv6) -> `<50ms` cutover to /relay/open!
        {
            let mut slot = session.p2p.lock().unwrap();
            let st = slot.as_mut().unwrap();
            st.cached_cloud_peers = Some((
                Instant::now(),
                vec![make_relay_test_entry(
                    pc_uuid,
                    "Sym-PC",
                    true,
                    true,
                    Vec::new(),
                    Vec::new(),
                    Some(dead_v4.to_string()),
                    NatType::Symmetric,
                    &node_url,
                )],
            ));
            let t0 = Instant::now();
            let _ = st.elect_and_connect(true);
            let hit_ts = relay_open_at
                .lock()
                .unwrap()
                .take()
                .expect("/relay/open must be called on cached double-symmetric");
            let cutover = hit_ts.saturating_duration_since(t0);
            assert_eq!(punch_hits.load(Ordering::Acquire), 0);
            assert_eq!(relay_open_hits.load(Ordering::Acquire), 2);
            assert!(
                cutover < Duration::from_millis(50),
                "cached double-symmetric cutover to /relay/open must be <50ms, took {cutover:?}"
            );
        }

        // Case 3: PC `NatType::Blocked` -> 0 /punch and `<50ms` cutover to /relay/open even if Phone is Cone!
        {
            let mut slot = session.p2p.lock().unwrap();
            let st = slot.as_mut().unwrap();
            st.self_stun_cache = Some((
                Instant::now(),
                DualStunResult {
                    public_ipv4: Some("198.51.100.10:41001".parse().unwrap()),
                    nat_type: NatType::Cone,
                },
            ));
            st.cached_cloud_peers = Some((
                Instant::now(),
                vec![make_relay_test_entry(
                    pc_uuid,
                    "Blocked-PC",
                    true,
                    true,
                    Vec::new(),
                    Vec::new(),
                    Some(dead_v4.to_string()),
                    NatType::Blocked,
                    &node_url,
                )],
            ));
            let t0 = Instant::now();
            let _ = st.elect_and_connect(true);
            let hit_ts = relay_open_at
                .lock()
                .unwrap()
                .take()
                .expect("/relay/open must be called on Blocked peer");
            let cutover = hit_ts.saturating_duration_since(t0);
            assert_eq!(punch_hits.load(Ordering::Acquire), 0);
            assert_eq!(relay_open_hits.load(Ordering::Acquire), 3);
            assert!(
                cutover < Duration::from_millis(50),
                "Blocked-peer cutover to /relay/open must be <50ms, took {cutover:?}"
            );
        }

        drop(session);
        let _ = stop_tx.send(true);
        rt.block_on(async {
            let _ = tokio::time::timeout(Duration::from_secs(2), hub_task).await;
            let _ = tokio::time::timeout(Duration::from_secs(2), s1_task).await;
            let _ = tokio::time::timeout(Duration::from_secs(2), s2_task).await;
        });
        drop(rt);
    }

    #[test]
    fn l0_lan_authenticated_cache_merge_and_offline_fallback_relay_map_with_anti_rollback() {
        use tokio::io::AsyncWriteExt as _;

        let sk = ime_p2p_quic::ClientSigningKey::generate("ck-l0-fb").unwrap();
        let mob_id = MlDsa87Identity::generate().unwrap();
        let pc_id = MlDsa87Identity::generate().unwrap();
        let mob_uuid = [0x01; 16];
        let pc_uuid = [0xB1; 16];
        let token = [0xB1; DEVICE_TOKEN_BYTES];
        let lan_key = [0x7C_u8; LAN_DISCOVERY_KEY_BYTES];
        let passport = test_make_passport("l0fb", now_unix_secs() + 86_400 * 10);

        let rt = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()
            .unwrap();

        // Part A: L0 LAN UDP responder + real ML-DSA-87 PC server, with ZERO cloud servers online!
        let pc_server = {
            let _g = rt.enter();
            ime_p2p_quic::P2pServer::bind(
                SocketAddr::from((Ipv4Addr::LOCALHOST, 0)),
                &pc_id,
                TrustPolicy::PinnedPubkeys(vec![mob_id.public_key_array()]),
            )
            .unwrap()
        };
        let pc_quic_addr = pc_server.local_addr().unwrap();
        let (stop_tx, stop_rx) = tokio::sync::watch::channel(false);

        let pc_task = rt.spawn({
            let mut stop_rx = stop_rx.clone();
            async move {
                loop {
                    tokio::select! {
                        _ = stop_rx.changed() => break,
                        Ok(Some(conn)) = pc_server.accept() => {
                            tokio::spawn(async move {
                                if let Ok(Ok((mut send, mut recv))) =
                                    tokio::time::timeout(Duration::from_secs(2), conn.accept_bi()).await
                                {
                                    if let Ok(env) = read_envelope_frame(&mut recv, ime_p2p_quic::MAX_PROBE_ENVELOPE_BYTES).await {
                                        if env.kind == ime_p2p_quic::PROBE_PING_KIND {
                                            let ping: ime_p2p_quic::ProbePingV1 = serde_json::from_str(&env.body).unwrap();
                                            let pong = ime_p2p_quic::ProbePongV1 {
                                                client_ts_us: ping.client_ts_us,
                                                device_name: "L0-LAN-PC".to_owned(),
                                                infer_benchmark_ms: 2,
                                                on_ac_power: true,
                                                has_neural: true,
                                                clipboard_sync_enabled: false,
                                                max_rank_candidate_chars: Some(MAX_RANK_CANDIDATE_CHARS as u8),
                                            };
                                            let reply = SyncEnvelope {
                                                kind: ime_p2p_quic::PROBE_PONG_KIND.to_owned(),
                                                revision: 1,
                                                body: serde_json::to_string(&pong).unwrap(),
                                            };
                                            let _ = write_envelope_frame_with_limit(&mut send, &reply, ime_p2p_quic::MAX_PROBE_ENVELOPE_BYTES).await;
                                            let _ = send.finish();
                                        }
                                    }
                                }
                                let _ = tokio::time::timeout(Duration::from_secs(3), conn.closed()).await;
                            });
                        }
                    }
                }
                pc_server.close();
            }
        });

        let l0_sock = rt.block_on(tokio::net::UdpSocket::bind("127.0.0.1:0")).unwrap();
        let l0_addr = l0_sock.local_addr().unwrap();
        let l0_state = Arc::new(Mutex::new(ime_p2p_quic::LanResponderState {
            lan_discovery_key: Some(lan_key),
            self_device_id: pc_uuid,
            quic_port: pc_quic_addr.port(),
        }));
        let l0_task = rt.spawn(ime_p2p_quic::run_lan_discovery_responder(
            l0_sock,
            l0_state,
            stop_rx.clone(),
        ));

        // Dead TCP address simulating unreachable cloud node during L0 offline test.
        let dead_tcp = std::net::TcpListener::bind("127.0.0.1:0")
            .unwrap()
            .local_addr()
            .unwrap();
        let dead_url = format!("http://{dead_tcp}");

        let mut blob = DeviceCredentialsBlob::new_unlinked(mob_uuid, &mob_id);
        blob.hub_base_url = dead_url.clone();
        blob.device_token = Some(token);
        blob.lan_discovery_key = Some(lan_key);
        blob.trusted_peers
            .push(make_relay_test_peer(pc_uuid, "L0-LAN-PC", &pc_id, true));
        let creds_bytes = blob.to_json_bytes().unwrap();

        let session = MobileImeSession::new(RunMode::SmartCollaborative).unwrap();
        session
            .configure_p2p_peer(creds_bytes.clone(), String::new())
            .unwrap();
        {
            let mut slot = session.p2p.lock().unwrap();
            let st = slot.as_mut().unwrap();
            test_seed_cloud_state(st, &sk, &dead_url, &passport);
            st.fallback_relay_map_url = format!("{dead_url}/relay-map.json");
            st.enable_l0_lan_probe_in_test = true;
            st.test_l0_probe_dest = Some(l0_addr);
        }

        assert!(
            session.wakeup_peer(),
            "L0 LAN discovery must connect without any cloud server"
        );
        let active = session.active_peer_info().expect("active peer");
        assert_eq!(active.channel, "LAN");
        assert!(active.is_lan);
        assert_eq!(active.device_name, "L0-LAN-PC");

        // Verify authenticated LAN address was emitted via HubCredentialsUpdate and merges cleanly.
        let upd_json = session
            .take_hub_credentials_update_json()
            .expect("authenticated LAN connect must emit HubCredentialsUpdate");
        let merged_bytes = merge_hub_credentials_update(creds_bytes.clone(), upd_json)
            .unwrap()
            .expect("merge must report changed=true");
        let merged_blob = DeviceCredentialsBlob::from_json_bytes(&merged_bytes).unwrap();
        assert!(
            merged_blob
                .cached_lan_addrs
                .iter()
                .any(|c| c.device_id == pc_uuid && c.addrs.contains(&pc_quic_addr.to_string())),
            "merged blob must contain ML-DSA-87-authenticated LAN addr"
        );

        // Verify merge_hub_credentials_update rejects public IP, RFC2544, and privileged port <1024.
        for bad_addr in ["1.2.3.4:41890", "198.18.0.5:41890", "192.168.1.5:80"] {
            let mut bad_upd = HubCredentialsUpdate::default();
            bad_upd.authenticated_lan_addr = Some((pc_uuid, bad_addr.to_owned()));
            let bad_json = serde_json::to_vec(&bad_upd).unwrap();
            assert!(
                merge_hub_credentials_update(creds_bytes.clone(), bad_json)
                    .unwrap()
                    .is_none(),
                "must reject invalid cached LAN addr {bad_addr}"
            );
        }
        // Real RFC1918 LAN addr is accepted.
        {
            let mut good_upd = HubCredentialsUpdate::default();
            good_upd.authenticated_lan_addr = Some((pc_uuid, "192.168.31.88:41890".to_owned()));
            let good_json = serde_json::to_vec(&good_upd).unwrap();
            let out = merge_hub_credentials_update(creds_bytes, good_json)
                .unwrap()
                .expect("RFC1918 LAN addr must merge");
            let parsed = DeviceCredentialsBlob::from_json_bytes(&out).unwrap();
            assert!(parsed
                .cached_lan_addrs
                .iter()
                .any(|c| c.addrs.contains(&"192.168.31.88:41890".to_owned())));
        }

        // Part B: Offline fallback `relay-map.json` — rejects tampered sig & rolled-back map_seq,
        // accepts valid higher map_seq=6 pointing to live cloud node!
        let live_cloud = rt.block_on(tokio::net::TcpListener::bind("127.0.0.1:0")).unwrap();
        let live_cloud_url = format!("http://{}", live_cloud.local_addr().unwrap());
        let pc_id_str = format_uuid(&pc_uuid);
        let mob_id_str = format_uuid(&mob_uuid);
        let pc_quic_str = pc_quic_addr.to_string();
        let live_cloud_task = rt.spawn({
            let mut stop_rx = stop_rx.clone();
            async move {
                loop {
                    tokio::select! {
                        _ = stop_rx.changed() => break,
                        Ok((mut stream, _)) = live_cloud.accept() => {
                            let _ = read_async_http_headers(&mut stream).await;
                            let body = format!(
                                r#"{{"self_device_id":"{mob_id_str}","node_id":"jp-live-2","peers":[{{"device_id":"{pc_id_str}","lan_addrs":["{pc_quic_str}"],"ipv6_addrs":[],"nat_type":"cone","infer_benchmark_ms":2,"on_ac_power":true,"relay_id":"jp-live-2","signal_ready":true,"updated_at":"2026-12-28T00:00:00Z"}}]}}"#
                            );
                            let resp = format!(
                                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                                body.len()
                            );
                            let _ = stream.write_all(resp.as_bytes()).await;
                            let _ = stream.flush().await;
                            let _ = stream.shutdown().await;
                        }
                    }
                }
            }
        });

        let (_, env_seq5) = test_make_signed_relay_map(&sk, "jp-dead-1", &dead_url, 5);
        let (_, mut tampered_env) = test_make_signed_relay_map(&sk, "jp-evil", &live_cloud_url, 99);
        tampered_env.sigs[0].sig_b64 =
            ime_p2p_quic::encode_b64url(&[0x42_u8; 64]); // corrupted signature!
        let (_, rollback_env) = test_make_signed_relay_map(&sk, "jp-old", &live_cloud_url, 3);
        let (_, valid_seq6_env) = test_make_signed_relay_map(&sk, "jp-live-2", &live_cloud_url, 6);

        let served_body: Arc<Mutex<String>> =
            Arc::new(Mutex::new(serde_json::to_string(&tampered_env).unwrap()));
        let fb_listener = rt.block_on(tokio::net::TcpListener::bind("127.0.0.1:0")).unwrap();
        let fb_url = format!("http://{}/relay-map.json", fb_listener.local_addr().unwrap());
        let fb_task = rt.spawn({
            let mut stop_rx = stop_rx.clone();
            let served_body = Arc::clone(&served_body);
            async move {
                loop {
                    tokio::select! {
                        _ = stop_rx.changed() => break,
                        Ok((mut stream, _)) = fb_listener.accept() => {
                            let _ = read_async_http_headers(&mut stream).await;
                            let body = served_body.lock().unwrap().clone();
                            let resp = format!(
                                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                                body.len()
                            );
                            let _ = stream.write_all(resp.as_bytes()).await;
                            let _ = stream.flush().await;
                            let _ = stream.shutdown().await;
                        }
                    }
                }
            }
        });

        session.sleep_p2p();
        {
            let mut slot = session.p2p.lock().unwrap();
            let st = slot.as_mut().unwrap();
            let ks = ClientKeySet::new(vec![sk.public_key()]).unwrap();
            let rm5 = ime_p2p_quic::verify_relay_map(&env_seq5, &ks, true).unwrap();
            st.relay_map_seq = rm5.map_seq;
            st.relay_map_sha384 = Some(rm5.raw_sha384.to_vec());
            st.relay_map = Some(rm5);
            st.relay_map_envelope = Some(env_seq5);
            st.fallback_relay_map_url = fb_url;
            st.cached_cloud_peers = None;
            st.cached_lan_addrs.clear();
            st.enable_l0_lan_probe_in_test = false;

            // 1) Tampered signature MUST be rejected.
            assert!(st.elect_and_connect(true).is_err());
            assert_eq!(st.relay_map_seq, 5);

            // 2) Valid signature with rolled-back map_seq=3 (< 5) MUST be rejected.
            *served_body.lock().unwrap() = serde_json::to_string(&rollback_env).unwrap();
            assert!(st.elect_and_connect(true).is_err());
            assert_eq!(st.relay_map_seq, 5);

            // 3) Valid signature with map_seq=6 updates RelayMap, discovers PC via live node, and connects!
            *served_body.lock().unwrap() = serde_json::to_string(&valid_seq6_env).unwrap();
            let _conn = st
                .elect_and_connect(true)
                .expect("valid fallback relay-map.json must fail over to live cloud node");
            assert_eq!(st.relay_map_seq, 6);
            assert_eq!(st.active_peer.as_ref().unwrap().device_name, "L0-LAN-PC");
        }
        assert!(
            session.take_hub_credentials_update_json().is_some(),
            "accepted fallback RelayMap must emit HubCredentialsUpdate for persistence"
        );

        session.sleep_p2p();
        drop(session);
        let _ = stop_tx.send(true);
        rt.block_on(async {
            let _ = tokio::time::timeout(Duration::from_secs(2), l0_task).await;
            let _ = tokio::time::timeout(Duration::from_secs(2), pc_task).await;
            let _ = tokio::time::timeout(Duration::from_secs(2), live_cloud_task).await;
            let _ = tokio::time::timeout(Duration::from_secs(2), fb_task).await;
        });
        drop(rt);
    }

    #[test]
    fn same_wakeup_passport_refresh_and_lan_connect_merges_without_lost_update() {
        use tokio::io::AsyncWriteExt as _;

        let sk = ime_p2p_quic::ClientSigningKey::generate("ck-merge-upd").unwrap();
        let ks = ClientKeySet::new(vec![sk.public_key()]).unwrap();
        let mob_id = MlDsa87Identity::generate().unwrap();
        let pc_id = MlDsa87Identity::generate().unwrap();
        let uid = [0x09; 16];
        let mob_uuid = [0x01; 16];
        let pc_uuid = [0xC1; 16];
        let token = [0xC1; DEVICE_TOKEN_BYTES];
        let lan_key = [0x6B_u8; LAN_DISCOVERY_KEY_BYTES];
        let p1 = test_make_passport("merge-p1", now_unix_secs() + 86_400 * 10);
        let p2 = test_make_passport("merge-p2", now_unix_secs() + 86_400 * 13);

        let rt = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()
            .unwrap();
        let (stop_tx, stop_rx) = tokio::sync::watch::channel(false);

        let pc_server = {
            let _g = rt.enter();
            ime_p2p_quic::P2pServer::bind(
                SocketAddr::from((Ipv4Addr::LOCALHOST, 0)),
                &pc_id,
                TrustPolicy::PinnedPubkeys(vec![mob_id.public_key_array()]),
            )
            .unwrap()
        };
        let pc_quic_addr = pc_server.local_addr().unwrap();
        let pc_task = rt.spawn({
            let mut stop_rx = stop_rx.clone();
            async move {
                loop {
                    tokio::select! {
                        _ = stop_rx.changed() => break,
                        Ok(Some(conn)) = pc_server.accept() => {
                            tokio::spawn(async move {
                                if let Ok(Ok((mut send, mut recv))) =
                                    tokio::time::timeout(Duration::from_secs(2), conn.accept_bi()).await
                                {
                                    if let Ok(env) = read_envelope_frame(&mut recv, ime_p2p_quic::MAX_PROBE_ENVELOPE_BYTES).await {
                                        if env.kind == ime_p2p_quic::PROBE_PING_KIND {
                                            let ping: ime_p2p_quic::ProbePingV1 = serde_json::from_str(&env.body).unwrap();
                                            let pong = ime_p2p_quic::ProbePongV1 {
                                                client_ts_us: ping.client_ts_us,
                                                device_name: "Merge-LAN-PC".to_owned(),
                                                infer_benchmark_ms: 2,
                                                on_ac_power: true,
                                                has_neural: true,
                                                clipboard_sync_enabled: false,
                                                max_rank_candidate_chars: Some(MAX_RANK_CANDIDATE_CHARS as u8),
                                            };
                                            let reply = SyncEnvelope {
                                                kind: ime_p2p_quic::PROBE_PONG_KIND.to_owned(),
                                                revision: 1,
                                                body: serde_json::to_string(&pong).unwrap(),
                                            };
                                            let _ = write_envelope_frame_with_limit(&mut send, &reply, ime_p2p_quic::MAX_PROBE_ENVELOPE_BYTES).await;
                                            let _ = send.finish();
                                        }
                                    }
                                }
                                let _ = tokio::time::timeout(Duration::from_secs(3), conn.closed()).await;
                            });
                        }
                    }
                }
                pc_server.close();
            }
        });

        let l0_sock = rt.block_on(tokio::net::UdpSocket::bind("127.0.0.1:0")).unwrap();
        let l0_addr = l0_sock.local_addr().unwrap();
        let l0_state = Arc::new(Mutex::new(ime_p2p_quic::LanResponderState {
            lan_discovery_key: Some(lan_key),
            self_device_id: pc_uuid,
            quic_port: pc_quic_addr.port(),
        }));
        let l0_task = rt.spawn(ime_p2p_quic::run_lan_discovery_responder(
            l0_sock,
            l0_state,
            stop_rx.clone(),
        ));

        let hub_listener = rt.block_on(tokio::net::TcpListener::bind("127.0.0.1:0")).unwrap();
        let hub_url = format!("http://{}", hub_listener.local_addr().unwrap());

        let base_ts = now_unix_secs().saturating_sub(86_400 * 2);
        let make_dir = |issued_at: i64| {
            let wire = ime_p2p_quic::PeerDirectoryWire {
                v: 1,
                uid: format_uuid(&uid),
                user_epoch: 1,
                dir_seq: 5,
                lan_discovery_key_b64: ime_p2p_quic::encode_b64url(&lan_key),
                issued_at,
                devices: vec![
                    ime_p2p_quic::PeerDirectoryDeviceWire {
                        device_id: format_uuid(&mob_uuid),
                        device_name: "Phone".to_owned(),
                        platform: "android".to_owned(),
                        can_serve_compute: false,
                        mldsa87_pubkey_b64: base64::engine::general_purpose::STANDARD.encode(mob_id.public_key_bytes()),
                        pubkey_sha384_hex: mob_id.fingerprint_sha384().iter().map(|b| format!("{b:02x}")).collect::<String>(),
                        passport_gen: 1,
                    },
                    ime_p2p_quic::PeerDirectoryDeviceWire {
                        device_id: format_uuid(&pc_uuid),
                        device_name: "Merge-LAN-PC".to_owned(),
                        platform: "windows".to_owned(),
                        can_serve_compute: true,
                        mldsa87_pubkey_b64: base64::engine::general_purpose::STANDARD.encode(pc_id.public_key_bytes()),
                        pubkey_sha384_hex: pc_id.fingerprint_sha384().iter().map(|b| format!("{b:02x}")).collect::<String>(),
                        passport_gen: 1,
                    },
                ],
            };
            let env = ime_p2p_quic::sign_envelope(ime_p2p_quic::DOMAIN_PEER_DIRECTORY, &wire, &[&sk]).unwrap();
            let v = ime_p2p_quic::verify_peer_directory(&env, &ks, Some(uid)).unwrap();
            (v, env)
        };
        let make_rm = |generated_at: i64| {
            let wire = ime_p2p_quic::RelayMapWire {
                v: 1,
                map_seq: 2,
                generated_at,
                nodes: vec![ime_p2p_quic::RelayMapNode {
                    id: "jp-merge-1".to_owned(),
                    region: "test-local".to_owned(),
                    signal_base_url: hub_url.clone(),
                    relay_ws_base_url: hub_url.replacen("http://", "ws://", 1),
                    stun_addrs: Vec::new(),
                    priority: 100,
                }],
            };
            let env = ime_p2p_quic::sign_envelope(ime_p2p_quic::DOMAIN_RELAY_MAP, &wire, &[&sk]).unwrap();
            let v = ime_p2p_quic::verify_relay_map(&env, &ks, true).unwrap();
            (v, env)
        };

        let (v_dir_t0, _) = make_dir(base_ts);
        let (v_rm_t0, rm_env_t0) = make_rm(base_ts);
        // Same dir_seq=5 and map_seq=2, but NEWER issued_at & generated_at (exact Go server behavior)!
        let (_, dir_env_t1) = make_dir(base_ts + 86_400);
        let (_, rm_env_t1) = make_rm(base_ts + 86_400);

        let p2_srv = p2.clone();
        let mob_id_str = format_uuid(&mob_uuid);
        let pc_id_str = format_uuid(&pc_uuid);
        let pc_quic_str = pc_quic_addr.to_string();
        let hub_task = rt.spawn({
            let mut stop_rx = stop_rx.clone();
            async move {
                loop {
                    tokio::select! {
                        _ = stop_rx.changed() => break,
                        Ok((mut stream, _)) = hub_listener.accept() => {
                            let (req, _) = read_async_http_headers(&mut stream).await;
                            let first_line = req.lines().next().unwrap_or("");
                            let body = if first_line.contains("/api/v1/ime/passport/refresh") {
                                serde_json::json!({
                                    "passport": p2_srv,
                                    "passport_expires_at": "2027-01-12T00:00:00Z",
                                    "peer_directory": dir_env_t1,
                                    "relay_map": rm_env_t1,
                                })
                                .to_string()
                            } else if first_line.contains("/api/v1/ime/peers") {
                                format!(
                                    r#"{{"self_device_id":"{mob_id_str}","node_id":"jp-merge-1","peers":[{{"device_id":"{pc_id_str}","lan_addrs":["{pc_quic_str}"],"ipv6_addrs":[],"nat_type":"cone","infer_benchmark_ms":2,"on_ac_power":true,"relay_id":"jp-merge-1","signal_ready":true,"updated_at":"2026-12-28T00:00:00Z"}}]}}"#
                                )
                            } else {
                                "{}".to_owned()
                            };
                            let resp = format!(
                                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                                body.len()
                            );
                            let _ = stream.write_all(resp.as_bytes()).await;
                            let _ = stream.flush().await;
                            let _ = stream.shutdown().await;
                        }
                    }
                }
            }
        });

        let mut blob = DeviceCredentialsBlob::new_unlinked(mob_uuid, &mob_id);
        blob.hub_base_url = hub_url.clone();
        blob.user_id = Some(uid);
        blob.user_epoch = 1;
        blob.dir_seq = 5;
        blob.peer_directory_sha384 = Some(v_dir_t0.content_sha384.to_vec());
        blob.lan_discovery_key = Some(lan_key);
        blob.device_token = Some(token);
        blob.passport = Some(p1);
        blob.passport_expires_at_unix = now_unix_secs() + 86_400 * 10;
        blob.passport_refreshed_at_unix = 0; // force 24h refresh on this wakeup!
        blob.relay_map_envelope = Some(rm_env_t0);
        blob.relay_map_seq = 2;
        blob.relay_map_sha384 = Some(v_rm_t0.content_sha384.to_vec());
        blob.trusted_peers
            .push(make_relay_test_peer(pc_uuid, "Merge-LAN-PC", &pc_id, true));
        let creds_bytes = blob.to_json_bytes().unwrap();

        let session = MobileImeSession::new(RunMode::SmartCollaborative).unwrap();
        session
            .configure_p2p_peer(creds_bytes.clone(), String::new())
            .unwrap();
        {
            let mut slot = session.p2p.lock().unwrap();
            let st = slot.as_mut().unwrap();
            st.client_keys = Arc::new(ks);
            st.relay_map = Some(v_rm_t0);
            st.peer_directory_peers = v_dir_t0
                .devices
                .iter()
                .map(|d| d.trusted_peer.clone())
                .collect();
            st.enable_l0_lan_probe_in_test = true;
            st.test_l0_probe_dest = Some(l0_addr);
        }

        assert!(session.wakeup_peer(), "wakeup must succeed over LAN while refreshing Passport");
        assert_eq!(session.active_peer_info().unwrap().channel, "LAN");

        let upd_json = session
            .take_hub_credentials_update_json()
            .expect("must emit merged HubCredentialsUpdate");
        let merged_bytes = merge_hub_credentials_update(creds_bytes, upd_json)
            .unwrap()
            .expect("merge must report changed=true");
        let merged = DeviceCredentialsBlob::from_json_bytes(&merged_bytes).unwrap();
        assert_eq!(
            merged.passport.as_deref(),
            Some(p2.as_str()),
            "LAN connect must NOT overwrite/lose refreshed Passport in the same wakeup"
        );
        assert!(merged.passport_refreshed_at_unix > 0);
        assert!(
            merged
                .cached_lan_addrs
                .iter()
                .any(|c| c.device_id == pc_uuid && c.addrs.contains(&pc_quic_addr.to_string())),
            "merged update must ALSO preserve authenticated LAN address"
        );

        session.sleep_p2p();
        drop(session);
        let _ = stop_tx.send(true);
        rt.block_on(async {
            let _ = tokio::time::timeout(Duration::from_secs(2), l0_task).await;
            let _ = tokio::time::timeout(Duration::from_secs(2), pc_task).await;
            let _ = tokio::time::timeout(Duration::from_secs(2), hub_task).await;
        });
        drop(rt);
    }

    #[test]
    fn double_symmetric_with_unreachable_lan_addrs_cuts_over_after_lan_headstart_and_prflx_is_bounded()
    {
        use std::sync::atomic::AtomicUsize;
        use tokio::io::AsyncWriteExt as _;

        let sk = ime_p2p_quic::ClientSigningKey::generate("ck-lan-sym").unwrap();
        let mob_id = MlDsa87Identity::generate().unwrap();
        let pc_id = MlDsa87Identity::generate().unwrap();
        let mob_uuid = [0x01; 16];
        let pc_uuid = [0xC2; 16];
        let token = [0xC2; DEVICE_TOKEN_BYTES];
        let lan_key = [0x7D_u8; LAN_DISCOVERY_KEY_BYTES];
        let passport = test_make_passport("lansym", now_unix_secs() + 86_400 * 10);

        let rt = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()
            .unwrap();
        let (stop_tx, stop_rx) = tokio::sync::watch::channel(false);

        // Silent UDP sockets that never reply to QUIC Initial (simulates unreachable office LAN IP
        // and unreachable PC public IPv4 on cross-network 5G!).
        let silent_lan_sock = rt.block_on(tokio::net::UdpSocket::bind("127.0.0.1:0")).unwrap();
        let silent_lan_addr = silent_lan_sock.local_addr().unwrap();
        let silent_wan_sock = rt.block_on(tokio::net::UdpSocket::bind("127.0.0.1:0")).unwrap();
        let silent_wan_addr = silent_wan_sock.local_addr().unwrap();

        let punch_hits = Arc::new(AtomicUsize::new(0));
        let relay_open_hits = Arc::new(AtomicUsize::new(0));
        let relay_open_at: Arc<Mutex<Option<Instant>>> = Arc::new(Mutex::new(None));

        let hub_listener = rt.block_on(tokio::net::TcpListener::bind("127.0.0.1:0")).unwrap();
        let node_url = format!("http://{}", hub_listener.local_addr().unwrap());
        let hub_task = rt.spawn({
            let mut stop_rx = stop_rx.clone();
            let punch_hits = Arc::clone(&punch_hits);
            let relay_open_hits = Arc::clone(&relay_open_hits);
            let relay_open_at = Arc::clone(&relay_open_at);
            async move {
                loop {
                    tokio::select! {
                        _ = stop_rx.changed() => break,
                        Ok((mut stream, _)) = hub_listener.accept() => {
                            let (req, _) = read_async_http_headers(&mut stream).await;
                            let first_line = req.lines().next().unwrap_or("");
                            let (status, body) = if first_line.contains("/api/v1/ime/punch") {
                                punch_hits.fetch_add(1, Ordering::AcqRel);
                                (
                                    "200 OK",
                                    r#"{"delivered":true,"target_nat_type":"symmetric"}"#.to_owned(),
                                )
                            } else if first_line.contains("/api/v1/ime/relay/open") {
                                relay_open_hits.fetch_add(1, Ordering::AcqRel);
                                *relay_open_at.lock().unwrap() = Some(Instant::now());
                                (
                                    "503 Service Unavailable",
                                    r#"{"error":{"code":"unavailable","message":"mock"}}"#.to_owned(),
                                )
                            } else {
                                ("404 Not Found", "{}".to_owned())
                            };
                            let resp = format!(
                                "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                                body.len()
                            );
                            let _ = stream.write_all(resp.as_bytes()).await;
                            let _ = stream.flush().await;
                            let _ = stream.shutdown().await;
                        }
                    }
                }
            }
        });

        let mut blob = DeviceCredentialsBlob::new_unlinked(mob_uuid, &mob_id);
        blob.hub_base_url = node_url.clone();
        blob.device_token = Some(token);
        blob.lan_discovery_key = Some(lan_key);
        blob.trusted_peers
            .push(make_relay_test_peer(pc_uuid, "Office-Sym-PC", &pc_id, true));

        let session = MobileImeSession::new(RunMode::SmartCollaborative).unwrap();
        session
            .configure_p2p_peer(blob.to_json_bytes().unwrap(), String::new())
            .unwrap();

        // Part A: Double-symmetric WITH PC advertising an unreachable LAN addr -> MUST skip /punch
        // and call /relay/open right after the 150ms LAN headstart (< 450ms), NOT stall 1200ms!
        {
            let mut slot = session.p2p.lock().unwrap();
            let st = slot.as_mut().unwrap();
            test_seed_cloud_state(st, &sk, &node_url, &passport);
            st.self_stun_cache = Some((
                Instant::now(),
                DualStunResult {
                    public_ipv4: Some("198.51.100.20:42001".parse().unwrap()),
                    nat_type: NatType::Symmetric,
                },
            ));
            st.cached_cloud_peers = Some((
                Instant::now(),
                vec![make_relay_test_entry(
                    pc_uuid,
                    "Office-Sym-PC",
                    true,
                    true,
                    vec![silent_lan_addr.to_string()],
                    Vec::new(),
                    Some(silent_wan_addr.to_string()),
                    NatType::Symmetric,
                    &node_url,
                )],
            ));
            let t0 = Instant::now();
            let _ = st.elect_and_connect(true);
            let hit_ts = relay_open_at
                .lock()
                .unwrap()
                .take()
                .expect("/relay/open must be called after 150ms LAN headstart");
            let cutover = hit_ts.saturating_duration_since(t0);
            assert_eq!(punch_hits.load(Ordering::Acquire), 0);
            assert_eq!(relay_open_hits.load(Ordering::Acquire), 1);
            assert!(
                cutover < Duration::from_millis(450),
                "double-symmetric with unreachable PC lan_addrs must cut over right after 150ms LAN headstart (not 1200ms), took {cutover:?}"
            );
        }

        // Part B: One-sided Cone phone + Symmetric PC with black-holed pc_v4 and no prflx arrival
        // must terminate cleanly within the bounded `PUNCH_PRFLX_LISTEN_WINDOW_MS` (well under 7s)!
        {
            let mut slot = session.p2p.lock().unwrap();
            let st = slot.as_mut().unwrap();
            st.self_stun_cache = Some((
                Instant::now(),
                DualStunResult {
                    public_ipv4: Some("198.51.100.20:42001".parse().unwrap()),
                    nat_type: NatType::Cone,
                },
            ));
            st.cached_cloud_peers = Some((
                Instant::now(),
                vec![make_relay_test_entry(
                    pc_uuid,
                    "Office-Sym-PC",
                    true,
                    true,
                    Vec::new(),
                    Vec::new(),
                    Some(silent_wan_addr.to_string()),
                    NatType::Symmetric,
                    &node_url,
                )],
            ));
            let t0 = Instant::now();
            let res = st.elect_and_connect(true);
            let elapsed = t0.elapsed();
            assert!(res.is_err());
            assert_eq!(punch_hits.load(Ordering::Acquire), 1);
            assert!(
                elapsed < Duration::from_millis(3_600),
                "punch_fut with no prflx arrival must terminate cleanly after bounded prflx window (not hang 7s), took {elapsed:?}"
            );
        }

        drop(session);
        drop(silent_lan_sock);
        drop(silent_wan_sock);
        let _ = stop_tx.send(true);
        rt.block_on(async {
            let _ = tokio::time::timeout(Duration::from_secs(2), hub_task).await;
        });
        drop(rt);
    }

    #[test]
    fn v6_fut_blackholed_first_addr_does_not_starve_second_or_hang_and_retry_succeeds() {
        use tokio::io::AsyncWriteExt as _;

        if std::net::UdpSocket::bind("[::1]:0").is_err() {
            return;
        }

        let sk = ime_p2p_quic::ClientSigningKey::generate("ck-v6-timeout").unwrap();
        let mob_id = MlDsa87Identity::generate().unwrap();
        let pc_id = MlDsa87Identity::generate().unwrap();
        let mob_uuid = [0x01; 16];
        let pc_uuid = [0xD1; 16];
        let token = [0xD1; DEVICE_TOKEN_BYTES];
        let lan_key = [0x4C_u8; LAN_DISCOVERY_KEY_BYTES];
        let passport = test_make_passport("v6timeout", now_unix_secs() + 86_400 * 10);

        let rt = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()
            .unwrap();
        let (stop_tx, stop_rx) = tokio::sync::watch::channel(false);

        let pc_server = {
            let _g = rt.enter();
            ime_p2p_quic::P2pServer::bind(
                SocketAddr::from((Ipv6Addr::LOCALHOST, 0)),
                &pc_id,
                TrustPolicy::PinnedPubkeys(vec![mob_id.public_key_array()]),
            )
            .unwrap()
        };
        let pc_v6_real = pc_server.local_addr().unwrap();
        let pc_task = rt.spawn({
            let mut stop_rx = stop_rx.clone();
            async move {
                loop {
                    tokio::select! {
                        _ = stop_rx.changed() => break,
                        Ok(Some(conn)) = pc_server.accept() => {
                            tokio::spawn(async move {
                                if let Ok(Ok((mut send, mut recv))) =
                                    tokio::time::timeout(Duration::from_secs(2), conn.accept_bi()).await
                                {
                                    if let Ok(env) = read_envelope_frame(
                                        &mut recv,
                                        ime_p2p_quic::MAX_PROBE_ENVELOPE_BYTES,
                                    )
                                    .await
                                    {
                                        if env.kind == ime_p2p_quic::PROBE_PING_KIND {
                                            let ping: ime_p2p_quic::ProbePingV1 =
                                                serde_json::from_str(&env.body).unwrap();
                                            let pong = ime_p2p_quic::ProbePongV1 {
                                                client_ts_us: ping.client_ts_us,
                                                device_name: "IPv6-Second-Addr-PC".to_owned(),
                                                infer_benchmark_ms: 2,
                                                on_ac_power: true,
                                                has_neural: true,
                                                clipboard_sync_enabled: false,
                                                max_rank_candidate_chars: Some(MAX_RANK_CANDIDATE_CHARS as u8),
                                            };
                                            let reply = SyncEnvelope {
                                                kind: ime_p2p_quic::PROBE_PONG_KIND.to_owned(),
                                                revision: 1,
                                                body: serde_json::to_string(&pong).unwrap(),
                                            };
                                            let _ = write_envelope_frame_with_limit(
                                                &mut send,
                                                &reply,
                                                ime_p2p_quic::MAX_PROBE_ENVELOPE_BYTES,
                                            )
                                            .await;
                                            let _ = send.finish();
                                        }
                                    }
                                }
                                let _ = tokio::time::timeout(Duration::from_secs(2), conn.closed()).await;
                            });
                        }
                    }
                }
                pc_server.close();
            }
        });

        // Silently black-holed IPv6 UDP socket (drops all packets without replying).
        let blackhole_v6 = rt.block_on(tokio::net::UdpSocket::bind("[::1]:0")).unwrap();
        let blackhole_v6_addr = blackhole_v6.local_addr().unwrap();

        // Delayed stateful IPv6 firewall proxy: drops ALL packets during attempt 0 (> 900ms),
        // then admits traffic so `attempt == 1` retry succeeds!
        let delayed_fw_ext = rt.block_on(tokio::net::UdpSocket::bind("[::1]:0")).unwrap();
        let delayed_fw_int = rt.block_on(tokio::net::UdpSocket::bind("[::1]:0")).unwrap();
        let delayed_fw_addr = delayed_fw_ext.local_addr().unwrap();
        let (delayed_punch_tx, mut delayed_punch_rx) = tokio::sync::mpsc::channel::<SocketAddr>(4);
        let delayed_fw_task = rt.spawn({
            let mut stop_rx = stop_rx.clone();
            async move {
                let mut open_at: Option<(Instant, SocketAddr)> = None;
                let mut buf_e = [0_u8; 2048];
                let mut buf_i = [0_u8; 2048];
                loop {
                    tokio::select! {
                        _ = stop_rx.changed() => break,
                        Some(mob_v6) = delayed_punch_rx.recv() => {
                            // Keep firewall shut for 980ms (> IPV6_PUNCH_CONNECT_TIMEOUT_MS=900ms)
                            // so `attempt == 0` must time out cleanly and `attempt == 1` connects!
                            open_at = Some((Instant::now() + Duration::from_millis(980), mob_v6));
                        }
                        Ok((n, from)) = delayed_fw_ext.recv_from(&mut buf_e) => {
                            if let Some((ready_at, peer)) = open_at {
                                if peer == from && Instant::now() >= ready_at {
                                    let _ = delayed_fw_int.send_to(&buf_e[..n], pc_v6_real).await;
                                }
                            }
                        }
                        Ok((n, _)) = delayed_fw_int.recv_from(&mut buf_i) => {
                            if let Some((ready_at, peer)) = open_at {
                                if Instant::now() >= ready_at {
                                    let _ = delayed_fw_ext.send_to(&buf_i[..n], peer).await;
                                }
                            }
                        }
                    }
                }
            }
        });

        let listener = rt.block_on(tokio::net::TcpListener::bind("127.0.0.1:0")).unwrap();
        let node_url = format!("http://{}", listener.local_addr().unwrap());
        let hub_task = rt.spawn({
            let mut stop_rx = stop_rx.clone();
            async move {
                loop {
                    tokio::select! {
                        _ = stop_rx.changed() => break,
                        Ok((mut stream, _)) = listener.accept() => {
                            let tx = delayed_punch_tx.clone();
                            tokio::spawn(async move {
                                let (hdrs, body) = read_async_http_headers(&mut stream).await;
                                if hdrs.contains("/api/v1/ime/punch") {
                                    if let Ok(v) = serde_json::from_slice::<serde_json::Value>(&body) {
                                        if let Some(arr) = v["ipv6_addrs"].as_array() {
                                            if let Some(sa) = arr
                                                .first()
                                                .and_then(|x| x.as_str())
                                                .and_then(|s| s.parse::<SocketAddr>().ok())
                                            {
                                                let _ = tx.send(sa).await;
                                            }
                                        }
                                    }
                                    let resp_body = r#"{"delivered":true,"target_nat_type":"cone"}"#;
                                    let resp = format!(
                                        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{resp_body}",
                                        resp_body.len()
                                    );
                                    let _ = stream.write_all(resp.as_bytes()).await;
                                } else {
                                    let resp = "HTTP/1.1 503 Service Unavailable\r\nContent-Length: 0\r\nConnection: close\r\n\r\n";
                                    let _ = stream.write_all(resp.as_bytes()).await;
                                }
                                let _ = stream.flush().await;
                                let _ = stream.shutdown().await;
                            });
                        }
                    }
                }
            }
        });

        let mut blob = DeviceCredentialsBlob::new_unlinked(mob_uuid, &mob_id);
        blob.hub_base_url = node_url.clone();
        blob.device_token = Some(token);
        blob.lan_discovery_key = Some(lan_key);
        blob.trusted_peers
            .push(make_relay_test_peer(pc_uuid, "IPv6-Second-Addr-PC", &pc_id, true));

        let session = MobileImeSession::new(RunMode::SmartCollaborative).unwrap();
        session
            .configure_p2p_peer(blob.to_json_bytes().unwrap(), String::new())
            .unwrap();

        // Part A1 (can_v6_punch): black-holed first IPv6 address must NOT starve reachable second!
        {
            let mut slot = session.p2p.lock().unwrap();
            let st = slot.as_mut().unwrap();
            test_seed_cloud_state(st, &sk, &node_url, &passport);
            st.cached_cloud_peers = Some((
                Instant::now(),
                vec![make_relay_test_entry(
                    pc_uuid,
                    "IPv6-Second-Addr-PC",
                    true,
                    true,
                    Vec::new(),
                    vec![blackhole_v6_addr.to_string(), pc_v6_real.to_string()],
                    None,
                    NatType::Cone,
                    &node_url,
                )],
            ));
            let t0 = Instant::now();
            let _conn = st
                .elect_and_connect(true)
                .expect("reachable second IPv6 addr must connect despite black-holed first addr");
            let elapsed = t0.elapsed();
            assert_eq!(st.active_peer.as_ref().unwrap().channel, "IPv6");
            assert!(
                elapsed < Duration::from_millis(850),
                "concurrent IPv6 connect must not stall on black-holed first addr, took {elapsed:?}"
            );
        }
        session.sleep_p2p();

        // Part A2 (non-punch `else` branch via direct `dial_single_target` with `cloud_ctx = None`):
        // black-holed first IPv6 address must NOT starve reachable second, and all-black-holed
        // terminates within IPV6_DIRECT_CONNECT_TIMEOUT_MS instead of hanging 30s!
        {
            let slot = session.p2p.lock().unwrap();
            let st = slot.as_ref().unwrap();
            let c4 = Arc::clone(&st.client_v4);
            let c6 = st.client_v6.clone();
            let tm = Arc::clone(&st.trusted_meta);
            let (_cancel_tx, cancel_rx) = tokio::sync::watch::channel(0_u64);

            let target_two = DialTarget {
                device_id: Some(pc_uuid),
                relay_target: None,
                signal_base_url: None,
                peer_nat_type: NatType::Unknown,
                fallback_name: "IPv6-Else".to_owned(),
                lan_addrs: Vec::new(),
                ipv6_addrs: vec![blackhole_v6_addr, pc_v6_real],
                stun_v4: None,
                fallback_infer_ms: 4,
                fallback_on_ac: true,
            };
            let t0 = Instant::now();
            let cand = rt.block_on(dial_single_target(
                target_two,
                Arc::clone(&c4),
                c6.clone(),
                None,
                Arc::clone(&tm),
                Arc::new(AtomicBool::new(false)),
                Arc::new(DialAttemptTelemetry::default()),
                Arc::new(tokio::sync::OnceCell::new()),
                None,
                None,
                cancel_rx.clone(),
                0,
            ));
            let elapsed = t0.elapsed();
            let cand = cand.expect("non-punch IPv6 must connect to second reachable addr");
            assert_eq!(cand.info.channel, "IPv6");
            assert!(
                elapsed < Duration::from_millis(850),
                "non-punch IPv6 must not stall on black-holed first addr, took {elapsed:?}"
            );
            cand.conn.close(0u32.into(), b"test-done");

            let target_dead = DialTarget {
                device_id: Some(pc_uuid),
                relay_target: None,
                signal_base_url: None,
                peer_nat_type: NatType::Unknown,
                fallback_name: "IPv6-Dead".to_owned(),
                lan_addrs: Vec::new(),
                ipv6_addrs: vec![blackhole_v6_addr],
                stun_v4: None,
                fallback_infer_ms: 4,
                fallback_on_ac: true,
            };
            let t_dead = Instant::now();
            let dead_res = rt.block_on(dial_single_target(
                target_dead,
                c4,
                c6,
                None,
                tm,
                Arc::new(AtomicBool::new(false)),
                Arc::new(DialAttemptTelemetry::default()),
                Arc::new(tokio::sync::OnceCell::new()),
                None,
                None,
                cancel_rx,
                0,
            ));
            let dead_elapsed = t_dead.elapsed();
            assert!(dead_res.is_none());
            assert!(
                dead_elapsed < Duration::from_millis(2_000),
                "all-black-holed non-punch IPv6 must time out promptly, took {dead_elapsed:?}"
            );
        }

        // Part B (`can_v6_punch` attempt == 1 retry): firewall stays shut for 980ms (> 900ms
        // attempt 0 timeout), then opens so `attempt == 1` connects cleanly!
        {
            let mut slot = session.p2p.lock().unwrap();
            let st = slot.as_mut().unwrap();
            st.cached_cloud_peers = Some((
                Instant::now(),
                vec![make_relay_test_entry(
                    pc_uuid,
                    "IPv6-Second-Addr-PC",
                    true,
                    true,
                    Vec::new(),
                    vec![delayed_fw_addr.to_string()],
                    None,
                    NatType::Cone,
                    &node_url,
                )],
            ));
            let t0 = Instant::now();
            let _conn = st
                .elect_and_connect(true)
                .expect("attempt == 1 IPv6 retry must succeed after attempt == 0 times out");
            let elapsed = t0.elapsed();
            assert_eq!(st.active_peer.as_ref().unwrap().channel, "IPv6");
            assert!(
                elapsed >= Duration::from_millis(900) && elapsed < Duration::from_millis(2_500),
                "expected attempt == 1 retry timing in [900ms, 2500ms], took {elapsed:?}"
            );
        }

        session.sleep_p2p();
        drop(session);
        drop(blackhole_v6);
        let _ = stop_tx.send(true);
        rt.block_on(async {
            let _ = tokio::time::timeout(Duration::from_secs(2), delayed_fw_task).await;
            let _ = tokio::time::timeout(Duration::from_secs(2), pc_task).await;
            let _ = tokio::time::timeout(Duration::from_secs(2), hub_task).await;
        });
        drop(rt);
    }

    #[test]
    fn passport_refresh_cloud_first_runs_l0_probe_with_fresh_key_when_cloud_peers_empty_or_failed() {
        use std::sync::atomic::AtomicUsize;
        use tokio::io::AsyncWriteExt as _;

        let sk = ime_p2p_quic::ClientSigningKey::generate("ck-l0-after-refresh").unwrap();
        let ks = ClientKeySet::new(vec![sk.public_key()]).unwrap();
        let mob_id = MlDsa87Identity::generate().unwrap();
        let pc_id = MlDsa87Identity::generate().unwrap();
        let uid = [0x17; 16];
        let mob_uuid = [0x01; 16];
        let pc_uuid = [0xE1; 16];
        let token = [0xE1; DEVICE_TOKEN_BYTES];
        let old_lan_key = [0x11_u8; LAN_DISCOVERY_KEY_BYTES];
        let new_lan_key = [0x22_u8; LAN_DISCOVERY_KEY_BYTES];
        let p_old = test_make_passport("old-pass", now_unix_secs() + 86_400 * 5);
        let p_fresh = test_make_passport("fresh-pass", now_unix_secs() + 86_400 * 14);

        let rt = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()
            .unwrap();
        let (stop_tx, stop_rx) = tokio::sync::watch::channel(false);

        // Real LAN PC QUIC server + L0 UDP responder using ONLY `new_lan_key` (rejects `old_lan_key`).
        let pc_server = {
            let _g = rt.enter();
            ime_p2p_quic::P2pServer::bind(
                SocketAddr::from((Ipv4Addr::LOCALHOST, 0)),
                &pc_id,
                TrustPolicy::PinnedPubkeys(vec![mob_id.public_key_array()]),
            )
            .unwrap()
        };
        let pc_quic_addr = pc_server.local_addr().unwrap();
        let pc_task = rt.spawn({
            let mut stop_rx = stop_rx.clone();
            async move {
                loop {
                    tokio::select! {
                        _ = stop_rx.changed() => break,
                        Ok(Some(conn)) = pc_server.accept() => {
                            tokio::spawn(async move {
                                if let Ok(Ok((mut send, mut recv))) =
                                    tokio::time::timeout(Duration::from_secs(2), conn.accept_bi()).await
                                {
                                    if let Ok(env) = read_envelope_frame(
                                        &mut recv,
                                        ime_p2p_quic::MAX_PROBE_ENVELOPE_BYTES,
                                    )
                                    .await
                                    {
                                        if env.kind == ime_p2p_quic::PROBE_PING_KIND {
                                            let ping: ime_p2p_quic::ProbePingV1 =
                                                serde_json::from_str(&env.body).unwrap();
                                            let pong = ime_p2p_quic::ProbePongV1 {
                                                client_ts_us: ping.client_ts_us,
                                                device_name: "Rotated-Key-LAN-PC".to_owned(),
                                                infer_benchmark_ms: 2,
                                                on_ac_power: true,
                                                has_neural: true,
                                                clipboard_sync_enabled: false,
                                                max_rank_candidate_chars: Some(MAX_RANK_CANDIDATE_CHARS as u8),
                                            };
                                            let reply = SyncEnvelope {
                                                kind: ime_p2p_quic::PROBE_PONG_KIND.to_owned(),
                                                revision: 1,
                                                body: serde_json::to_string(&pong).unwrap(),
                                            };
                                            let _ = write_envelope_frame_with_limit(
                                                &mut send,
                                                &reply,
                                                ime_p2p_quic::MAX_PROBE_ENVELOPE_BYTES,
                                            )
                                            .await;
                                            let _ = send.finish();
                                        }
                                    }
                                }
                                let _ = tokio::time::timeout(Duration::from_secs(2), conn.closed()).await;
                            });
                        }
                    }
                }
                pc_server.close();
            }
        });

        let l0_sock = rt.block_on(tokio::net::UdpSocket::bind("127.0.0.1:0")).unwrap();
        let l0_addr = l0_sock.local_addr().unwrap();
        let l0_state = Arc::new(Mutex::new(ime_p2p_quic::LanResponderState {
            lan_discovery_key: Some(new_lan_key),
            self_device_id: pc_uuid,
            quic_port: pc_quic_addr.port(),
        }));
        let l0_task = rt.spawn(ime_p2p_quic::run_lan_discovery_responder(
            l0_sock,
            l0_state,
            stop_rx.clone(),
        ));

        // Unreachable cached LAN socket so `has_any_l0_source == true` and concurrent race runs.
        let stale_cached_sock = rt.block_on(tokio::net::UdpSocket::bind("127.0.0.1:0")).unwrap();
        let stale_cached_addr = stale_cached_sock.local_addr().unwrap();

        let hub_listener = rt.block_on(tokio::net::TcpListener::bind("127.0.0.1:0")).unwrap();
        let hub_url = format!("http://{}", hub_listener.local_addr().unwrap());

        let cloud_mode = Arc::new(AtomicUsize::new(0)); // 0 => 200 empty peers; 1 => 503 failure
        let cloud_mode_srv = Arc::clone(&cloud_mode);
        let refresh_hits = Arc::new(AtomicUsize::new(0));
        let refresh_hits_srv = Arc::clone(&refresh_hits);

        let dir_wire = ime_p2p_quic::PeerDirectoryWire {
            v: 1,
            uid: format_uuid(&uid),
            user_epoch: 1,
            dir_seq: 6,
            lan_discovery_key_b64: ime_p2p_quic::encode_b64url(&new_lan_key),
            issued_at: now_unix_secs(),
            devices: vec![
                ime_p2p_quic::PeerDirectoryDeviceWire {
                    device_id: format_uuid(&mob_uuid),
                    device_name: "Phone".to_owned(),
                    platform: "android".to_owned(),
                    can_serve_compute: false,
                    mldsa87_pubkey_b64: base64::engine::general_purpose::STANDARD
                        .encode(mob_id.public_key_bytes()),
                    pubkey_sha384_hex: mob_id
                        .fingerprint_sha384()
                        .iter()
                        .map(|b| format!("{b:02x}"))
                        .collect::<String>(),
                    passport_gen: 1,
                },
                ime_p2p_quic::PeerDirectoryDeviceWire {
                    device_id: format_uuid(&pc_uuid),
                    device_name: "Rotated-Key-LAN-PC".to_owned(),
                    platform: "windows".to_owned(),
                    can_serve_compute: true,
                    mldsa87_pubkey_b64: base64::engine::general_purpose::STANDARD
                        .encode(pc_id.public_key_bytes()),
                    pubkey_sha384_hex: pc_id
                        .fingerprint_sha384()
                        .iter()
                        .map(|b| format!("{b:02x}"))
                        .collect::<String>(),
                    passport_gen: 1,
                },
            ],
        };
        let dir_env =
            ime_p2p_quic::sign_envelope(ime_p2p_quic::DOMAIN_PEER_DIRECTORY, &dir_wire, &[&sk])
                .unwrap();
        let (rm_verified, rm_env) = test_make_signed_relay_map(&sk, "jp-fresh-1", &hub_url, 3);
        let refresh_body = serde_json::json!({
            "passport": p_fresh,
            "passport_expires_at": "2099-01-01T00:00:00Z",
            "peer_directory": dir_env,
            "relay_map": rm_env,
        })
        .to_string();

        let fallback_hits = Arc::new(AtomicUsize::new(0));
        let fallback_hits_srv = Arc::clone(&fallback_hits);
        let mob_uuid_str = format_uuid(&mob_uuid);
        let hub_task = rt.spawn({
            let mut stop_rx = stop_rx.clone();
            let refresh_body = refresh_body.clone();
            async move {
                loop {
                    tokio::select! {
                        _ = stop_rx.changed() => break,
                        Ok((mut stream, _)) = hub_listener.accept() => {
                            let (hdrs, _) = read_async_http_headers(&mut stream).await;
                            let first_line = hdrs.lines().next().unwrap_or("");
                            let (status, body) = if first_line.contains("/api/v1/ime/passport/refresh") {
                                refresh_hits_srv.fetch_add(1, Ordering::AcqRel);
                                ("200 OK", refresh_body.clone())
                            } else if first_line.contains("/api/v1/ime/peers") {
                                if cloud_mode_srv.load(Ordering::Acquire) == 0 {
                                    (
                                        "200 OK",
                                        format!(
                                            r#"{{"self_device_id":"{mob_uuid_str}","node_id":"jp-fresh-1","peers":[]}}"#
                                        ),
                                    )
                                } else {
                                    ("503 Service Unavailable", r#"{"error":{"code":"unavailable","message":"down"}}"#.to_owned())
                                }
                            } else if first_line.contains("/relay-map.json") {
                                fallback_hits_srv.fetch_add(1, Ordering::AcqRel);
                                ("503 Service Unavailable", "{}".to_owned())
                            } else {
                                ("404 Not Found", "{}".to_owned())
                            };
                            let resp = format!(
                                "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                                body.len()
                            );
                            let _ = stream.write_all(resp.as_bytes()).await;
                            let _ = stream.flush().await;
                            let _ = stream.shutdown().await;
                        }
                    }
                }
            }
        });

        let mut blob = DeviceCredentialsBlob::new_unlinked(mob_uuid, &mob_id);
        blob.hub_base_url = hub_url.clone();
        blob.user_id = Some(uid);
        blob.user_epoch = 1;
        blob.dir_seq = 5;
        blob.device_token = Some(token);
        blob.lan_discovery_key = Some(old_lan_key);
        blob.passport = Some(p_old);
        blob.passport_expires_at_unix = now_unix_secs() + 86_400 * 5;
        blob.passport_refreshed_at_unix = 0; // force `need_passport_refresh = true`!
        blob.relay_map_seq = rm_verified.map_seq;
        blob.relay_map_sha384 = Some(rm_verified.raw_sha384.to_vec());
        blob.relay_map_envelope = Some(rm_env);
        blob.trusted_peers.push(make_relay_test_peer(
            pc_uuid,
            "Rotated-Key-LAN-PC",
            &pc_id,
            true,
        ));
        blob.record_authenticated_lan_addr(pc_uuid, stale_cached_addr, true);

        let session = MobileImeSession::new(RunMode::SmartCollaborative).unwrap();
        session
            .configure_p2p_peer(blob.to_json_bytes().unwrap(), String::new())
            .unwrap();

        // Case 1: fast `refresh_handle` returns `CloudFirst` with rotated `new_lan_key`, then
        // cloud `/peers` returns valid 200 OK with 0 online compute peers -> MUST NOT hit fallback
        // relay-map and MUST run L0 probe with `new_lan_key`!
        {
            let mut slot = session.p2p.lock().unwrap();
            let st = slot.as_mut().unwrap();
            st.client_keys = Arc::new(ks.clone());
            st.relay_map = Some(rm_verified.clone());
            st.fallback_relay_map_url = format!("{hub_url}/relay-map.json");
            st.enable_l0_lan_probe_in_test = true;
            st.test_l0_probe_dest = Some(l0_addr);
            st.cached_cloud_peers = None;

            let _conn = st
                .elect_and_connect(true)
                .expect("post-refresh L0 fallback must discover LAN PC when cloud returns 0 peers");
            assert_eq!(st.lan_discovery_key, Some(new_lan_key));
            let info = st.active_peer.as_ref().unwrap();
            assert_eq!(info.channel, "LAN");
            assert_eq!(info.device_name, "Rotated-Key-LAN-PC");
        }
        assert_eq!(refresh_hits.load(Ordering::Acquire), 1);
        assert_eq!(
            fallback_hits.load(Ordering::Acquire),
            0,
            "Case 1 must parse valid 200 OK empty /peers without falling back to /relay-map.json"
        );

        // Case 2: fast `refresh_handle` returns `CloudFirst`, then cloud `/peers` FAILS with 503
        // -> MUST still run L0 probe with `new_lan_key` and connect via LAN!
        session.sleep_p2p();
        // Wait past `RESPONDER_PER_IP_COOLDOWN` (100ms) on loopback before re-probing L0 responder.
        std::thread::sleep(Duration::from_millis(120));
        cloud_mode.store(1, Ordering::Release);
        {
            let mut slot = session.p2p.lock().unwrap();
            let st = slot.as_mut().unwrap();
            st.dir_seq = 5;
            st.lan_discovery_key = Some(old_lan_key);
            st.passport_refreshed_at_unix = 0; // force `need_passport_refresh = true` again
            st.cached_cloud_peers = None;
            st.cached_lan_addrs = vec![ime_p2p_quic::CachedLanPeerAddrs {
                device_id: pc_uuid,
                addrs: vec![stale_cached_addr.to_string()],
            }];

            let _conn = st
                .elect_and_connect(true)
                .expect("post-refresh L0 fallback must discover LAN PC when cloud /peers fails 503");
            assert_eq!(st.lan_discovery_key, Some(new_lan_key));
            let info = st.active_peer.as_ref().unwrap();
            assert_eq!(info.channel, "LAN");
            assert_eq!(info.device_name, "Rotated-Key-LAN-PC");
        }
        assert_eq!(refresh_hits.load(Ordering::Acquire), 2);
        assert_eq!(
            fallback_hits.load(Ordering::Acquire),
            1,
            "Case 2 (503 /peers) should attempt fallback /relay-map.json before L0 recovery"
        );

        session.sleep_p2p();
        drop(session);
        drop(stale_cached_sock);
        let _ = stop_tx.send(true);
        rt.block_on(async {
            let _ = tokio::time::timeout(Duration::from_secs(2), l0_task).await;
            let _ = tokio::time::timeout(Duration::from_secs(2), pc_task).await;
            let _ = tokio::time::timeout(Duration::from_secs(2), hub_task).await;
        });
        drop(rt);
    }

    #[test]
    fn merge_hub_credentials_update_ignores_lan_cache_for_unpaired_or_revoked_peers() {
        let mob_id = MlDsa87Identity::generate().unwrap();
        let pc_active_id = MlDsa87Identity::generate().unwrap();
        let pc_revoked_id = MlDsa87Identity::generate().unwrap();
        let mob_uuid = [0x01; 16];
        let pc_active_uuid = [0xB1; 16];
        let pc_revoked_uuid = [0xB2; 16];
        let pc_unpaired_uuid = [0xB3; 16];

        let mut blob = DeviceCredentialsBlob::new_unlinked(mob_uuid, &mob_id);
        blob.trusted_peers.push(make_relay_test_peer(
            pc_active_uuid,
            "Active-PC",
            &pc_active_id,
            true,
        ));
        blob.trusted_peers.push(make_relay_test_peer(
            pc_revoked_uuid,
            "Revoked-PC",
            &pc_revoked_id,
            true,
        ));
        blob.record_revoked_peer(pc_revoked_uuid, &pc_revoked_id.fingerprint_sha384());
        let creds_bytes = blob.to_json_bytes().unwrap();

        // 1) Unpaired/unlinked peer (not in `trusted_peers`) MUST NOT create orphan `cached_lan_addrs`.
        let mut upd_unpaired = HubCredentialsUpdate::default();
        upd_unpaired.authenticated_lan_addr =
            Some((pc_unpaired_uuid, "192.168.10.20:41890".to_owned()));
        assert!(
            merge_hub_credentials_update(
                creds_bytes.clone(),
                serde_json::to_vec(&upd_unpaired).unwrap(),
            )
            .unwrap()
            .is_none(),
            "stale LAN update for unpaired/unlinked peer must be ignored"
        );

        // 2) Revoked peer (even if still present in `trusted_peers`) MUST NOT be cached.
        let mut upd_revoked = HubCredentialsUpdate::default();
        upd_revoked.authenticated_lan_addr =
            Some((pc_revoked_uuid, "192.168.10.21:41890".to_owned()));
        assert!(
            merge_hub_credentials_update(
                creds_bytes.clone(),
                serde_json::to_vec(&upd_revoked).unwrap(),
            )
            .unwrap()
            .is_none(),
            "stale LAN update for revoked peer must be ignored"
        );

        // 3) Self device_id MUST NOT be cached.
        let mut upd_self = HubCredentialsUpdate::default();
        upd_self.authenticated_lan_addr = Some((mob_uuid, "192.168.10.22:41890".to_owned()));
        assert!(
            merge_hub_credentials_update(
                creds_bytes.clone(),
                serde_json::to_vec(&upd_self).unwrap(),
            )
            .unwrap()
            .is_none(),
            "LAN update for self device_id must be ignored"
        );

        // 4) Mixed batch (`authenticated_lan_addrs`) records ONLY the active non-revoked trusted peer!
        let mut upd_mixed = HubCredentialsUpdate::default();
        upd_mixed.authenticated_lan_addrs = vec![
            (pc_unpaired_uuid, "192.168.10.20:41890".to_owned()),
            (pc_revoked_uuid, "192.168.10.21:41890".to_owned()),
            (pc_active_uuid, "192.168.10.23:41890".to_owned()),
        ];
        let merged_bytes = merge_hub_credentials_update(
            creds_bytes,
            serde_json::to_vec(&upd_mixed).unwrap(),
        )
        .unwrap()
        .expect("active trusted peer LAN addr must merge");
        let merged = DeviceCredentialsBlob::from_json_bytes(&merged_bytes).unwrap();
        assert_eq!(merged.cached_lan_addrs.len(), 1);
        assert_eq!(merged.cached_lan_addrs[0].device_id, pc_active_uuid);
        assert_eq!(
            merged.cached_lan_addrs[0].addrs,
            vec!["192.168.10.23:41890".to_owned()]
        );

        // 5) `remove_trusted_peer` purges `cached_lan_addrs` on disk, and `configure_p2p_peer`
        //    strips any pre-existing orphan/revoked `cached_lan_addrs` on load.
        let removed_bytes =
            remove_trusted_peer(merged_bytes, encode_hex(&pc_active_uuid)).unwrap();
        let after_remove = DeviceCredentialsBlob::from_json_bytes(&removed_bytes).unwrap();
        assert!(
            after_remove.cached_lan_addrs.is_empty(),
            "remove_trusted_peer must purge cached_lan_addrs for removed peer"
        );

        let mut dirty_blob = DeviceCredentialsBlob::new_unlinked(mob_uuid, &mob_id);
        dirty_blob.trusted_peers.push(make_relay_test_peer(
            pc_active_uuid,
            "Active-PC",
            &pc_active_id,
            true,
        ));
        dirty_blob.cached_lan_addrs.push(ime_p2p_quic::CachedLanPeerAddrs {
            device_id: pc_unpaired_uuid,
            addrs: vec!["192.168.10.99:41890".to_owned()],
        });
        dirty_blob.cached_lan_addrs.push(ime_p2p_quic::CachedLanPeerAddrs {
            device_id: pc_active_uuid,
            addrs: vec!["192.168.10.23:41890".to_owned()],
        });
        let session = MobileImeSession::new(RunMode::SmartCollaborative).unwrap();
        session
            .configure_p2p_peer(dirty_blob.to_json_bytes().unwrap(), String::new())
            .unwrap();
        {
            let slot = session.p2p.lock().unwrap();
            let st = slot.as_ref().unwrap();
            assert_eq!(st.cached_lan_addrs.len(), 1);
            assert_eq!(st.cached_lan_addrs[0].device_id, pc_active_uuid);
        }

        // 6) `merge_hub_credentials_update` must NOT roll back a newer Passport expiry.
        let mut pass_blob = DeviceCredentialsBlob::new_unlinked(mob_uuid, &mob_id);
        pass_blob.device_token = Some([0x33; DEVICE_TOKEN_BYTES]);
        pass_blob.passport = Some("v1.rk.newer.sig".to_owned());
        pass_blob.passport_expires_at_unix = 2_000_000_000;
        let mut stale_pass_upd = HubCredentialsUpdate::default();
        stale_pass_upd.passport = Some("v1.rk.older.sig".to_owned());
        stale_pass_upd.passport_expires_at_unix = Some(1_900_000_000);
        assert!(
            merge_hub_credentials_update(
                pass_blob.to_json_bytes().unwrap(),
                serde_json::to_vec(&stale_pass_upd).unwrap(),
            )
            .unwrap()
            .is_none(),
            "stale Passport with earlier expiry must not overwrite newer Passport"
        );
    }

    #[test]
    fn l0_winner_revoked_peer_and_key_rotation_purges_cached_and_discovered_lan() {
        use std::sync::atomic::AtomicUsize;
        use tokio::io::AsyncWriteExt as _;

        let sk = ime_p2p_quic::ClientSigningKey::generate("ck-l0-revoke").unwrap();
        let ks = ClientKeySet::new(vec![sk.public_key()]).unwrap();
        let mob_id = MlDsa87Identity::generate().unwrap();
        let pc_a_id = MlDsa87Identity::generate().unwrap();
        let pc_b_id = MlDsa87Identity::generate().unwrap();
        let uid = [0x29; 16];
        let mob_uuid = [0x01; 16];
        let pc_a_uuid = [0xA1; 16];
        let pc_b_uuid = [0xB2; 16];
        let token = [0x29; DEVICE_TOKEN_BYTES];
        let old_lan_key = [0x31_u8; LAN_DISCOVERY_KEY_BYTES];
        let new_lan_key = [0x42_u8; LAN_DISCOVERY_KEY_BYTES];
        let p_old = test_make_passport("old-rev", now_unix_secs() + 86_400 * 5);
        let p_new = test_make_passport("new-rev", now_unix_secs() + 86_400 * 14);

        let rt = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()
            .unwrap();
        let (stop_tx, stop_rx) = tokio::sync::watch::channel(false);

        let pc_a_accepts = Arc::new(AtomicUsize::new(0));
        let pc_a_accepts_bg = Arc::clone(&pc_a_accepts);
        let pc_a_probed_notify = Arc::new(tokio::sync::Notify::new());
        let pc_a_probed_bg = Arc::clone(&pc_a_probed_notify);
        let pc_a_server = {
            let _g = rt.enter();
            ime_p2p_quic::P2pServer::bind(
                SocketAddr::from((Ipv4Addr::LOCALHOST, 0)),
                &pc_a_id,
                TrustPolicy::PinnedPubkeys(vec![mob_id.public_key_array()]),
            )
            .unwrap()
        };
        let pc_a_addr = pc_a_server.local_addr().unwrap();
        let pc_a_task = rt.spawn({
            let mut stop_rx = stop_rx.clone();
            async move {
                loop {
                    tokio::select! {
                        _ = stop_rx.changed() => break,
                        Ok(Some(conn)) = pc_a_server.accept() => {
                            pc_a_accepts_bg.fetch_add(1, Ordering::AcqRel);
                            let probed_notify = Arc::clone(&pc_a_probed_bg);
                            tokio::spawn(async move {
                                if let Ok(Ok((mut send, mut recv))) =
                                    tokio::time::timeout(Duration::from_secs(2), conn.accept_bi()).await
                                {
                                    if let Ok(env) = read_envelope_frame(&mut recv, ime_p2p_quic::MAX_PROBE_ENVELOPE_BYTES).await {
                                        if env.kind == ime_p2p_quic::PROBE_PING_KIND {
                                            let ping: ime_p2p_quic::ProbePingV1 = serde_json::from_str(&env.body).unwrap();
                                            let pong = ime_p2p_quic::ProbePongV1 {
                                                client_ts_us: ping.client_ts_us,
                                                device_name: "Revoked-PC-A".to_owned(),
                                                infer_benchmark_ms: 2,
                                                on_ac_power: true,
                                                has_neural: true,
                                                clipboard_sync_enabled: false,
                                                max_rank_candidate_chars: Some(MAX_RANK_CANDIDATE_CHARS as u8),
                                            };
                                            let reply = SyncEnvelope {
                                                kind: ime_p2p_quic::PROBE_PONG_KIND.to_owned(),
                                                revision: 1,
                                                body: serde_json::to_string(&pong).unwrap(),
                                            };
                                            let _ = write_envelope_frame_with_limit(&mut send, &reply, ime_p2p_quic::MAX_PROBE_ENVELOPE_BYTES).await;
                                            let _ = send.finish();
                                            probed_notify.notify_waiters();
                                        }
                                    }
                                }
                                let _ = tokio::time::timeout(Duration::from_secs(2), conn.closed()).await;
                            });
                        }
                    }
                }
                pc_a_server.close();
            }
        });

        let pc_b_server = {
            let _g = rt.enter();
            ime_p2p_quic::P2pServer::bind(
                SocketAddr::from((Ipv4Addr::LOCALHOST, 0)),
                &pc_b_id,
                TrustPolicy::PinnedPubkeys(vec![mob_id.public_key_array()]),
            )
            .unwrap()
        };
        let pc_b_addr = pc_b_server.local_addr().unwrap();
        let pc_b_task = rt.spawn({
            let mut stop_rx = stop_rx.clone();
            async move {
                loop {
                    tokio::select! {
                        _ = stop_rx.changed() => break,
                        Ok(Some(conn)) = pc_b_server.accept() => {
                            tokio::spawn(async move {
                                if let Ok(Ok((mut send, mut recv))) =
                                    tokio::time::timeout(Duration::from_secs(2), conn.accept_bi()).await
                                {
                                    if let Ok(env) = read_envelope_frame(&mut recv, ime_p2p_quic::MAX_PROBE_ENVELOPE_BYTES).await {
                                        if env.kind == ime_p2p_quic::PROBE_PING_KIND {
                                            let ping: ime_p2p_quic::ProbePingV1 = serde_json::from_str(&env.body).unwrap();
                                            let pong = ime_p2p_quic::ProbePongV1 {
                                                client_ts_us: ping.client_ts_us,
                                                device_name: "Fresh-PC-B".to_owned(),
                                                infer_benchmark_ms: 2,
                                                on_ac_power: true,
                                                has_neural: true,
                                                clipboard_sync_enabled: false,
                                                max_rank_candidate_chars: Some(MAX_RANK_CANDIDATE_CHARS as u8),
                                            };
                                            let reply = SyncEnvelope {
                                                kind: ime_p2p_quic::PROBE_PONG_KIND.to_owned(),
                                                revision: 1,
                                                body: serde_json::to_string(&pong).unwrap(),
                                            };
                                            let _ = write_envelope_frame_with_limit(&mut send, &reply, ime_p2p_quic::MAX_PROBE_ENVELOPE_BYTES).await;
                                            let _ = send.finish();
                                        }
                                    }
                                }
                                let _ = tokio::time::timeout(Duration::from_secs(2), conn.closed()).await;
                            });
                        }
                    }
                }
                pc_b_server.close();
            }
        });

        // Shared L0 UDP socket answering `old_lan_key -> PC_A` and `new_lan_key -> PC_B`.
        let l0_sock = rt.block_on(tokio::net::UdpSocket::bind("127.0.0.1:0")).unwrap();
        let l0_addr = l0_sock.local_addr().unwrap();
        let l0_task = rt.spawn({
            let mut stop_rx = stop_rx.clone();
            async move {
                let mut buf = [0_u8; 64];
                loop {
                    tokio::select! {
                        _ = stop_rx.changed() => break,
                        Ok((n, from)) = l0_sock.recv_from(&mut buf) => {
                            if let Some((tag, nonce)) = ime_p2p_quic::decode_lan_probe(&buf[..n]) {
                                let now_s = now_unix_secs() as u64;
                                if ime_p2p_quic::verify_lan_discovery_tag8(&old_lan_key, &pc_a_uuid, &tag, now_s) {
                                    let reply = ime_p2p_quic::encode_lan_response(&old_lan_key, &pc_a_uuid, &nonce, pc_a_addr.port());
                                    let _ = l0_sock.send_to(&reply, from).await;
                                } else if ime_p2p_quic::verify_lan_discovery_tag8(&new_lan_key, &pc_b_uuid, &tag, now_s) {
                                    let reply = ime_p2p_quic::encode_lan_response(&new_lan_key, &pc_b_uuid, &nonce, pc_b_addr.port());
                                    let _ = l0_sock.send_to(&reply, from).await;
                                }
                            }
                        }
                    }
                }
            }
        });

        let hub_listener = rt.block_on(tokio::net::TcpListener::bind("127.0.0.1:0")).unwrap();
        let hub_url = format!("http://{}", hub_listener.local_addr().unwrap());
        let (rm_verified, rm_env) = test_make_signed_relay_map(&sk, "jp-rev-1", &hub_url, 2);

        let make_dev = |id: [u8; 16], name: &str, plat: &str, srv: bool, ident: &MlDsa87Identity| {
            ime_p2p_quic::PeerDirectoryDeviceWire {
                device_id: format_uuid(&id),
                device_name: name.to_owned(),
                platform: plat.to_owned(),
                can_serve_compute: srv,
                mldsa87_pubkey_b64: base64::engine::general_purpose::STANDARD
                    .encode(ident.public_key_bytes()),
                pubkey_sha384_hex: ident
                    .fingerprint_sha384()
                    .iter()
                    .map(|b| format!("{b:02x}"))
                    .collect::<String>(),
                passport_gen: 1,
            }
        };

        // Directory 1: revokes PC_A, keeps PC_B, rotates `lan_discovery_key -> new_lan_key`.
        let dir_revoke_a = ime_p2p_quic::sign_envelope(
            ime_p2p_quic::DOMAIN_PEER_DIRECTORY,
            &ime_p2p_quic::PeerDirectoryWire {
                v: 1,
                uid: format_uuid(&uid),
                user_epoch: 1,
                dir_seq: 9,
                lan_discovery_key_b64: ime_p2p_quic::encode_b64url(&new_lan_key),
                issued_at: now_unix_secs(),
                devices: vec![
                    make_dev(mob_uuid, "Phone", "android", false, &mob_id),
                    make_dev(pc_b_uuid, "Fresh-PC-B", "windows", true, &pc_b_id),
                ],
            },
            &[&sk],
        )
        .unwrap();
        let refresh_revoke_a = serde_json::json!({
            "passport": p_new,
            "passport_expires_at": "2099-01-01T00:00:00Z",
            "peer_directory": dir_revoke_a,
            "relay_map": rm_env,
        })
        .to_string();

        // Mode 0: release refresh right after PC_A replies to PROBE_PING (deterministically
        // hitting `ConcurrentOutcome::L0Winner` while finishing well inside L0Winner's 120ms wait),
        // revoking PC_A and rotating `lan_discovery_key`; `/peers` returns empty 200 OK.
        // Mode 1: release refresh 401 unauthorized (self revoked) right after PC_A replies.
        let hub_mode = Arc::new(AtomicUsize::new(0));
        let hub_mode_srv = Arc::clone(&hub_mode);
        let mob_uuid_str = format_uuid(&mob_uuid);
        let hub_task = rt.spawn({
            let mut stop_rx = stop_rx.clone();
            let probed_wait = Arc::clone(&pc_a_probed_notify);
            async move {
                loop {
                    tokio::select! {
                        _ = stop_rx.changed() => break,
                        Ok((mut stream, _)) = hub_listener.accept() => {
                            let mode = hub_mode_srv.load(Ordering::Acquire);
                            let body_a = refresh_revoke_a.clone();
                            let mob_str = mob_uuid_str.clone();
                            let probed_wait = Arc::clone(&probed_wait);
                            tokio::spawn(async move {
                                let (hdrs, _) = read_async_http_headers(&mut stream).await;
                                let first_line = hdrs.lines().next().unwrap_or("");
                                let (status, body) = if first_line.contains("/api/v1/ime/passport/refresh") {
                                    // Wait until L0 has connected & probed PC_A, then reply within
                                    // L0Winner's 120ms grace window so `L0Winner` is deterministically exercised!
                                    let _ = tokio::time::timeout(
                                        Duration::from_millis(800),
                                        probed_wait.notified(),
                                    )
                                    .await;
                                    tokio::time::sleep(Duration::from_millis(10)).await;
                                    if mode == 0 {
                                        ("200 OK", body_a)
                                    } else {
                                        ("401 Unauthorized", r#"{"error":{"code":"unauthorized","message":"revoked"}}"#.to_owned())
                                    }
                                } else if first_line.contains("/api/v1/ime/peers") {
                                    (
                                        "200 OK",
                                        format!(
                                            r#"{{"self_device_id":"{mob_str}","node_id":"jp-rev-1","peers":[]}}"#
                                        ),
                                    )
                                } else {
                                    ("404 Not Found", "{}".to_owned())
                                };
                                let resp = format!(
                                    "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                                    body.len()
                                );
                                let _ = stream.write_all(resp.as_bytes()).await;
                                let _ = stream.flush().await;
                                let _ = stream.shutdown().await;
                            });
                        }
                    }
                }
            }
        });

        // Subcase 1: L0 discovers & wins on PC_A with `old_lan_key`, refresh revokes PC_A and rotates
        // to `new_lan_key` -> MUST evict PC_A from `cached_lan_addrs` + `l0_discovered_lan`, re-probe
        // with `new_lan_key`, and connect to PC_B without ever redialing PC_A!
        let mut blob = DeviceCredentialsBlob::new_unlinked(mob_uuid, &mob_id);
        blob.hub_base_url = hub_url.clone();
        blob.user_id = Some(uid);
        blob.user_epoch = 1;
        blob.dir_seq = 8;
        blob.device_token = Some(token);
        blob.lan_discovery_key = Some(old_lan_key);
        blob.passport = Some(p_old.clone());
        blob.passport_expires_at_unix = now_unix_secs() + 86_400 * 5;
        blob.passport_refreshed_at_unix = 0;
        blob.relay_map_seq = rm_verified.map_seq;
        blob.relay_map_sha384 = Some(rm_verified.raw_sha384.to_vec());
        blob.relay_map_envelope = Some(rm_env.clone());
        blob.trusted_peers
            .push(make_relay_test_peer(pc_a_uuid, "Revoked-PC-A", &pc_a_id, true));
        blob.record_authenticated_lan_addr(pc_a_uuid, pc_a_addr, true);

        let session = MobileImeSession::new(RunMode::SmartCollaborative).unwrap();
        session
            .configure_p2p_peer(blob.to_json_bytes().unwrap(), String::new())
            .unwrap();
        {
            let mut slot = session.p2p.lock().unwrap();
            let st = slot.as_mut().unwrap();
            st.client_keys = Arc::new(ks.clone());
            st.relay_map = Some(rm_verified.clone());
            st.enable_l0_lan_probe_in_test = true;
            st.test_l0_probe_dest = Some(l0_addr);

            let _conn = st
                .elect_and_connect(true)
                .expect("after L0Winner revocation + key rotation, must re-probe and connect to PC_B");
            assert_eq!(st.active_peer.as_ref().unwrap().device_name, "Fresh-PC-B");
            assert!(
                !st.cached_lan_addrs.iter().any(|c| c.device_id == pc_a_uuid),
                "revoked PC_A must be purged from live cached_lan_addrs"
            );
        }
        assert_eq!(
            pc_a_accepts.load(Ordering::Acquire),
            1,
            "PC_A must not be re-dialed after L0Winner eviction"
        );

        // Subcase 2: Self revoked via `imehub` 401 after `L0Winner` connected to PC_A ->
        // MUST purge PC_A from `cached_lan_addrs` AND `l0_discovered_lan`, NOT re-dial PC_A, and
        // report `peer_offline`!
        session.sleep_p2p();
        hub_mode.store(1, Ordering::Release);
        pc_a_accepts.store(0, Ordering::Release);
        let session2 = MobileImeSession::new(RunMode::SmartCollaborative).unwrap();
        session2
            .configure_p2p_peer(blob.to_json_bytes().unwrap(), String::new())
            .unwrap();
        {
            let mut slot = session2.p2p.lock().unwrap();
            let st = slot.as_mut().unwrap();
            st.client_keys = Arc::new(ks);
            st.relay_map = Some(rm_verified);
            st.enable_l0_lan_probe_in_test = true;
            st.test_l0_probe_dest = Some(l0_addr);

            let res = st.elect_and_connect(true);
            assert!(res.is_err(), "self-revoked Hub account with no local QR peers must fail");
            assert!(st.device_token.is_none());
            assert!(st.lan_discovery_key.is_none());
            assert!(
                st.cached_lan_addrs.is_empty(),
                "handle_hub_unauthorized must purge hub_only cached_lan_addrs"
            );
            assert_eq!(st.last_direct_fail_reason, "peer_offline");
        }
        assert_eq!(
            pc_a_accepts.load(Ordering::Acquire),
            1,
            "self-revoked wakeup must not re-dial PC_A from stale l0_discovered_lan or cached_lan_addrs"
        );

        drop(session);
        drop(session2);
        let _ = stop_tx.send(true);
        rt.block_on(async {
            let _ = tokio::time::timeout(Duration::from_secs(2), l0_task).await;
            let _ = tokio::time::timeout(Duration::from_secs(2), pc_a_task).await;
            let _ = tokio::time::timeout(Duration::from_secs(2), pc_b_task).await;
            let _ = tokio::time::timeout(Duration::from_secs(2), hub_task).await;
        });
        drop(rt);
    }

    #[test]
    fn cold_stun_double_symmetric_with_blackholed_v6_tightens_relay_to_400ms() {
        use tokio::io::AsyncWriteExt as _;

        let sk = ime_p2p_quic::ClientSigningKey::generate("ck-cold-sym-v6").unwrap();
        let mob_id = MlDsa87Identity::generate().unwrap();
        let pc_id = MlDsa87Identity::generate().unwrap();
        let mob_uuid = [0x01; 16];
        let pc_uuid = [0xD4; 16];
        let token = [0xD4; DEVICE_TOKEN_BYTES];
        let lan_key = [0x6D_u8; LAN_DISCOVERY_KEY_BYTES];
        let passport = test_make_passport("coldsymv6", now_unix_secs() + 86_400 * 10);

        let rt = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()
            .unwrap();
        let (stop_tx, stop_rx) = tokio::sync::watch::channel(false);

        // Two STUN reflectors returning DIFFERENT ports -> Mobile classified as `NatType::Symmetric`!
        let stun_sock1 = rt.block_on(tokio::net::UdpSocket::bind("127.0.0.1:0")).unwrap();
        let stun_sock2 = rt.block_on(tokio::net::UdpSocket::bind("127.0.0.1:0")).unwrap();
        let stun_addr1 = stun_sock1.local_addr().unwrap();
        let stun_addr2 = stun_sock2.local_addr().unwrap();
        let spawn_sym_stun = |sock: tokio::net::UdpSocket,
                              reported_port: u16,
                              mut stop: tokio::sync::watch::Receiver<bool>| {
            rt.spawn(async move {
                let mut buf = [0_u8; 64];
                loop {
                    tokio::select! {
                        _ = stop.changed() => break,
                        Ok((n, from)) = sock.recv_from(&mut buf) => {
                            if n == ime_p2p_quic::STUN_REQ_BYTES {
                                let mut tx_id = [0_u8; 16];
                                tx_id.copy_from_slice(&buf[8..24]);
                                let fake_obs = SocketAddr::new(from.ip(), reported_port);
                                let resp = ime_p2p_quic::encode_probe_response(fake_obs, tx_id);
                                let _ = sock.send_to(&resp, from).await;
                            }
                        }
                    }
                }
            })
        };
        let stun_task1 = spawn_sym_stun(stun_sock1, 51001, stop_rx.clone());
        let stun_task2 = spawn_sym_stun(stun_sock2, 52002, stop_rx.clone());

        // Blackholed loopback IPv6 socket (routable, silently drops all UDP packets).
        let blackhole_v6 = rt.block_on(tokio::net::UdpSocket::bind("[::1]:0")).unwrap();
        let blackhole_v6_addr = blackhole_v6.local_addr().unwrap();

        let relay_open_at: Arc<Mutex<Option<Instant>>> = Arc::new(Mutex::new(None));
        let relay_open_at_bg = Arc::clone(&relay_open_at);
        let listener = rt.block_on(tokio::net::TcpListener::bind("127.0.0.1:0")).unwrap();
        let node_url = format!("http://{}", listener.local_addr().unwrap());
        let hub_task = rt.spawn({
            let mut stop_rx = stop_rx.clone();
            async move {
                loop {
                    tokio::select! {
                        _ = stop_rx.changed() => break,
                        Ok((mut stream, _)) = listener.accept() => {
                            let open_slot = Arc::clone(&relay_open_at_bg);
                            tokio::spawn(async move {
                                let (hdrs, _) = read_async_http_headers(&mut stream).await;
                                let resp = if hdrs.contains("/api/v1/ime/relay/open") {
                                    *open_slot.lock().unwrap() = Some(Instant::now());
                                    "HTTP/1.1 503 Service Unavailable\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
                                } else {
                                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: 43\r\nConnection: close\r\n\r\n{\"delivered\":true,\"target_nat_type\":\"cone\"}"
                                };
                                let _ = stream.write_all(resp.as_bytes()).await;
                                let _ = stream.flush().await;
                                let _ = stream.shutdown().await;
                            });
                        }
                    }
                }
            }
        });

        let mut blob = DeviceCredentialsBlob::new_unlinked(mob_uuid, &mob_id);
        blob.hub_base_url = node_url.clone();
        blob.device_token = Some(token);
        blob.lan_discovery_key = Some(lan_key);
        blob.trusted_peers
            .push(make_relay_test_peer(pc_uuid, "Sym-With-Dead-V6", &pc_id, true));

        let session = MobileImeSession::new(RunMode::SmartCollaborative).unwrap();
        session
            .configure_p2p_peer(blob.to_json_bytes().unwrap(), String::new())
            .unwrap();
        let dial_started = Instant::now();
        {
            let mut slot = session.p2p.lock().unwrap();
            let st = slot.as_mut().unwrap();
            test_seed_cloud_state(st, &sk, &node_url, &passport);
            st.self_stun_cache = None; // cold STUN cache!
            st.cached_cloud_peers = Some((
                Instant::now(),
                vec![make_relay_test_entry(
                    pc_uuid,
                    "Sym-With-Dead-V6",
                    true,
                    true,
                    Vec::new(),
                    vec![blackhole_v6_addr.to_string()],
                    Some("203.0.113.9:51234".to_owned()),
                    NatType::Symmetric,
                    &node_url,
                )],
            ));
            let _ = st.elect_and_connect_with_stun(true, Some(vec![stun_addr1, stun_addr2]));
        }
        let open_ts = relay_open_at
            .lock()
            .unwrap()
            .expect("relay/open must be invoked after tight 400ms IPv6 headstart");
        let wait_ms = open_ts.saturating_duration_since(dial_started).as_millis();
        assert!(
            (350..900).contains(&wait_ms),
            "cold-STUN double-symmetric + blackholed IPv6 must tighten relay headstart to ~400ms (not 1200ms), observed {wait_ms}ms"
        );

        drop(session);
        drop(blackhole_v6);
        let _ = stop_tx.send(true);
        rt.block_on(async {
            let _ = tokio::time::timeout(Duration::from_secs(2), hub_task).await;
            let _ = tokio::time::timeout(Duration::from_secs(2), stun_task1).await;
            let _ = tokio::time::timeout(Duration::from_secs(2), stun_task2).await;
        });
        drop(rt);
    }

    #[test]
    fn track_a2_pre_punch_opens_address_restricted_cone_pinhole_before_http_punch() {
        use std::sync::atomic::AtomicUsize;
        use tokio::io::AsyncWriteExt as _;

        let sk = ime_p2p_quic::ClientSigningKey::generate("ck-a2-prepunch").unwrap();
        let mob_id = MlDsa87Identity::generate().unwrap();
        let pc_id = MlDsa87Identity::generate().unwrap();
        let mob_uuid = [0x01; 16];
        let pc_uuid = [0xF2; 16];
        let token = [0xF2; DEVICE_TOKEN_BYTES];
        let lan_key = [0x7E_u8; LAN_DISCOVERY_KEY_BYTES];
        let passport = test_make_passport("a2prepunch", now_unix_secs() + 86_400 * 10);

        let rt = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()
            .unwrap();
        let (stop_tx, stop_rx) = tokio::sync::watch::channel(false);

        let pc_server = {
            let _g = rt.enter();
            ime_p2p_quic::P2pServer::bind(
                SocketAddr::from((Ipv4Addr::LOCALHOST, 0)),
                &pc_id,
                TrustPolicy::PinnedPubkeys(vec![mob_id.public_key_array()]),
            )
            .unwrap()
        };
        let pc_real_addr = pc_server.local_addr().unwrap();
        let pc_task = rt.spawn(async move {
            if let Ok(Ok(Some(conn))) =
                tokio::time::timeout(Duration::from_secs(5), pc_server.accept()).await
            {
                if let Ok(Ok((mut send, mut recv))) =
                    tokio::time::timeout(Duration::from_secs(2), conn.accept_bi()).await
                {
                    if let Ok(env) = read_envelope_frame(
                        &mut recv,
                        ime_p2p_quic::MAX_PROBE_ENVELOPE_BYTES,
                    )
                    .await
                    {
                        if env.kind == ime_p2p_quic::PROBE_PING_KIND {
                            let ping: ime_p2p_quic::ProbePingV1 =
                                serde_json::from_str(&env.body).unwrap();
                            let pong = ime_p2p_quic::ProbePongV1 {
                                client_ts_us: ping.client_ts_us,
                                device_name: "AddrRestricted-PrePunch-PC".to_owned(),
                                infer_benchmark_ms: 3,
                                on_ac_power: true,
                                has_neural: true,
                                clipboard_sync_enabled: false,
                                max_rank_candidate_chars: Some(MAX_RANK_CANDIDATE_CHARS as u8),
                            };
                            let reply = SyncEnvelope {
                                kind: ime_p2p_quic::PROBE_PONG_KIND.to_owned(),
                                revision: 1,
                                body: serde_json::to_string(&pong).unwrap(),
                            };
                            let _ = write_envelope_frame_with_limit(
                                &mut send,
                                &reply,
                                ime_p2p_quic::MAX_PROBE_ENVELOPE_BYTES,
                            )
                            .await;
                            let _ = send.finish();
                        }
                    }
                }
                let _ = tokio::time::timeout(Duration::from_secs(2), conn.closed()).await;
            }
            pc_server.close();
        });

        let stun_sock1 = rt.block_on(tokio::net::UdpSocket::bind("127.0.0.1:0")).unwrap();
        let stun_sock2 = rt.block_on(tokio::net::UdpSocket::bind("127.0.0.1:0")).unwrap();
        let stun_addr1 = stun_sock1.local_addr().unwrap();
        let stun_addr2 = stun_sock2.local_addr().unwrap();
        let spawn_stun =
            |sock: tokio::net::UdpSocket, mut stop: tokio::sync::watch::Receiver<bool>| {
                rt.spawn(async move {
                    let mut buf = [0_u8; 64];
                    loop {
                        tokio::select! {
                            _ = stop.changed() => break,
                            Ok((n, from)) = sock.recv_from(&mut buf) => {
                                if n == ime_p2p_quic::STUN_REQ_BYTES {
                                    let mut tx_id = [0_u8; 16];
                                    tx_id.copy_from_slice(&buf[8..24]);
                                    let resp = ime_p2p_quic::encode_probe_response(from, tx_id);
                                    let _ = sock.send_to(&resp, from).await;
                                }
                            }
                        }
                    }
                })
            };
        let stun_task1 = spawn_stun(stun_sock1, stop_rx.clone());
        let stun_task2 = spawn_stun(stun_sock2, stop_rx.clone());

        // Mobile's Address-Restricted Cone NAT pinhole detector watching `pc_v4`:
        // sets `mobile_pinhole_opened = true` ONLY when Mobile sends an authenticated `CNHP` v2
        // packet to `pc_v4`.
        let pc_stun_sock = rt.block_on(tokio::net::UdpSocket::bind("127.0.0.1:0")).unwrap();
        let pc_stun_addr = pc_stun_sock.local_addr().unwrap();
        let mobile_pinhole_opened = Arc::new(AtomicBool::new(false));
        let mobile_pinhole_bg = Arc::clone(&mobile_pinhole_opened);
        let pinhole_task = rt.spawn({
            let mut stop_rx = stop_rx.clone();
            async move {
                let mut buf = [0_u8; 128];
                loop {
                    tokio::select! {
                        _ = stop_rx.changed() => break,
                        Ok((n, _from)) = pc_stun_sock.recv_from(&mut buf) => {
                            let now_s = now_unix_secs() as u64;
                            if ime_p2p_quic::verify_punch_packet_v2(
                                &buf[..n],
                                &lan_key,
                                &mob_uuid,
                                &pc_uuid,
                                now_s,
                            ) {
                                mobile_pinhole_bg.store(true, Ordering::Release);
                            }
                        }
                    }
                }
            }
        });

        let (punch_tx, mut punch_rx) = tokio::sync::mpsc::channel::<SocketAddr>(4);
        let relay_open_hits = Arc::new(AtomicUsize::new(0));
        let relay_open_hits_bg = Arc::clone(&relay_open_hits);
        let dropped_before_pinhole = Arc::new(AtomicBool::new(false));
        let dropped_before_pinhole_bg = Arc::clone(&dropped_before_pinhole);

        // Mock relay node: immediately triggers PC upon receiving `/punch`, then intentionally
        // delays the HTTP 200 response by 120ms so any post-HTTP burst would be too late!
        let listener = rt.block_on(tokio::net::TcpListener::bind("127.0.0.1:0")).unwrap();
        let node_url = format!("http://{}", listener.local_addr().unwrap());
        let hub_task = rt.spawn({
            let mut stop_rx = stop_rx.clone();
            async move {
                loop {
                    tokio::select! {
                        _ = stop_rx.changed() => break,
                        Ok((mut stream, _)) = listener.accept() => {
                            let ptx = punch_tx.clone();
                            let r_hits = Arc::clone(&relay_open_hits_bg);
                            tokio::spawn(async move {
                                let (hdrs, body) = read_async_http_headers(&mut stream).await;
                                if hdrs.contains("/api/v1/ime/punch") {
                                    if let Ok(v) = serde_json::from_slice::<serde_json::Value>(&body) {
                                        if let Some(sa) = v["stun_ipv4"]
                                            .as_str()
                                            .and_then(|s| s.parse::<SocketAddr>().ok())
                                        {
                                            let _ = ptx.send(sa).await;
                                        }
                                    }
                                    // Delay HTTP 200 response so Mobile CANNOT rely on post-/punch burst!
                                    tokio::time::sleep(Duration::from_millis(120)).await;
                                    let resp_body = r#"{"delivered":true,"target_nat_type":"symmetric"}"#;
                                    let resp = format!(
                                        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{resp_body}",
                                        resp_body.len()
                                    );
                                    let _ = stream.write_all(resp.as_bytes()).await;
                                } else if hdrs.contains("/api/v1/ime/relay/open") {
                                    r_hits.fetch_add(1, Ordering::AcqRel);
                                    let resp = "HTTP/1.1 503 Service Unavailable\r\nContent-Length: 0\r\nConnection: close\r\n\r\n";
                                    let _ = stream.write_all(resp.as_bytes()).await;
                                }
                            });
                        }
                    }
                }
            }
        });

        // Strict Address-Restricted Cone NAT gate + Symmetric NAT PC: sends a SINGLE returning
        // `CNHP` v2 packet immediately upon `/punch` arrival; DROPS it if `mobile_pinhole_opened`
        // is not already true!
        let sym_gate_task = rt.spawn({
            let mut stop_rx = stop_rx.clone();
            let pinhole = Arc::clone(&mobile_pinhole_opened);
            async move {
                let mob_v4_opt = tokio::select! {
                    _ = stop_rx.changed() => None,
                    v = punch_rx.recv() => v,
                };
                let Some(mob_v4) = mob_v4_opt else {
                    return;
                };
                // Give loopback kernel ~10ms for the pre-punch UDP datagram already sent before
                // TCP `/punch` to be read by `pinhole_task` (still 110ms before HTTP 200!).
                for _ in 0..10 {
                    if pinhole.load(Ordering::Acquire) {
                        break;
                    }
                    tokio::time::sleep(Duration::from_millis(2)).await;
                }
                if !pinhole.load(Ordering::Acquire) {
                    dropped_before_pinhole_bg.store(true, Ordering::Release);
                    return;
                }
                let sym_out = tokio::net::UdpSocket::bind("127.0.0.1:0").await.unwrap();
                let sym_in = tokio::net::UdpSocket::bind("127.0.0.1:0").await.unwrap();
                assert_ne!(sym_out.local_addr().unwrap(), pc_stun_addr);
                let pkt = ime_p2p_quic::encode_punch_packet_v2(
                    &lan_key,
                    &pc_uuid,
                    &mob_uuid,
                    now_unix_secs() as u64,
                );
                let _ = sym_out.send_to(&pkt, mob_v4).await;

                let mut buf_m = [0_u8; 2048];
                let mut buf_p = [0_u8; 2048];
                loop {
                    tokio::select! {
                        _ = stop_rx.changed() => break,
                        Ok((n, _)) = sym_out.recv_from(&mut buf_m) => {
                            let _ = sym_in.send_to(&buf_m[..n], pc_real_addr).await;
                        }
                        Ok((n, _)) = sym_in.recv_from(&mut buf_p) => {
                            let _ = sym_out.send_to(&buf_p[..n], mob_v4).await;
                        }
                    }
                }
            }
        });

        let mut blob = DeviceCredentialsBlob::new_unlinked(mob_uuid, &mob_id);
        blob.hub_base_url = node_url.clone();
        blob.device_token = Some(token);
        blob.lan_discovery_key = Some(lan_key);
        blob.trusted_peers.push(make_relay_test_peer(
            pc_uuid,
            "AddrRestricted-PrePunch-PC",
            &pc_id,
            true,
        ));

        let session = MobileImeSession::new(RunMode::SmartCollaborative).unwrap();
        session
            .configure_p2p_peer(blob.to_json_bytes().unwrap(), String::new())
            .unwrap();
        {
            let mut slot = session.p2p.lock().unwrap();
            let st = slot.as_mut().unwrap();
            test_seed_cloud_state(st, &sk, &node_url, &passport);
            st.cached_cloud_peers = Some((
                Instant::now(),
                vec![make_relay_test_entry(
                    pc_uuid,
                    "AddrRestricted-PrePunch-PC",
                    true,
                    true,
                    Vec::new(),
                    Vec::new(),
                    Some(pc_stun_addr.to_string()),
                    NatType::Symmetric,
                    &node_url,
                )],
            ));
            let _conn = st
                .elect_and_connect_with_stun(true, Some(vec![stun_addr1, stun_addr2]))
                .expect("pre-punch must open Address-Restricted Cone NAT pinhole before HTTP /punch returns");
            let info = st.active_peer.as_ref().unwrap();
            assert_eq!(info.channel, "STUN");
            assert_eq!(info.device_name, "AddrRestricted-PrePunch-PC");
            assert!(st.active_relay.is_none());
        }
        assert!(
            mobile_pinhole_opened.load(Ordering::Acquire),
            "mobile must send authenticated CNHP v2 to pc_v4 before HTTP /punch"
        );
        assert!(
            !dropped_before_pinhole.load(Ordering::Acquire),
            "PC's first returning CNHP v2 must not be dropped by Address-Restricted Cone NAT"
        );
        assert_eq!(relay_open_hits.load(Ordering::Acquire), 0);

        session.sleep_p2p();
        drop(session);
        let _ = stop_tx.send(true);
        rt.block_on(async {
            let _ = tokio::time::timeout(Duration::from_secs(2), sym_gate_task).await;
            let _ = tokio::time::timeout(Duration::from_secs(2), pinhole_task).await;
            let _ = tokio::time::timeout(Duration::from_secs(2), pc_task).await;
            let _ = tokio::time::timeout(Duration::from_secs(2), hub_task).await;
            let _ = tokio::time::timeout(Duration::from_secs(2), stun_task1).await;
            let _ = tokio::time::timeout(Duration::from_secs(2), stun_task2).await;
        });
        drop(rt);
    }

    #[test]
    fn offline_l0_lan_beats_blackholed_cloud_and_inline_cloud_401_retries_without_failing() {
        use std::sync::atomic::AtomicUsize;
        use tokio::io::AsyncWriteExt as _;

        let sk = ime_p2p_quic::ClientSigningKey::generate("ck-off-401").unwrap();
        let ks = ClientKeySet::new(vec![sk.public_key()]).unwrap();
        let mob_id = MlDsa87Identity::generate().unwrap();
        let pc_id = MlDsa87Identity::generate().unwrap();
        let uid = [0x09; 16];
        let mob_uuid = [0x01; 16];
        let pc_uuid = [0xC3; 16];
        let token = [0xC3; DEVICE_TOKEN_BYTES];
        let lan_key = [0x8E_u8; LAN_DISCOVERY_KEY_BYTES];
        let p1 = test_make_passport("old-p1", now_unix_secs() + 86_400 * 10);
        let p2 = test_make_passport("fresh-p2", now_unix_secs() + 86_400 * 13);

        let rt = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()
            .unwrap();
        let (stop_tx, stop_rx) = tokio::sync::watch::channel(false);

        let pc_server = {
            let _g = rt.enter();
            ime_p2p_quic::P2pServer::bind(
                SocketAddr::from((Ipv4Addr::LOCALHOST, 0)),
                &pc_id,
                TrustPolicy::PinnedPubkeys(vec![mob_id.public_key_array()]),
            )
            .unwrap()
        };
        let pc_quic_addr = pc_server.local_addr().unwrap();
        let pc_task = rt.spawn({
            let mut stop_rx = stop_rx.clone();
            async move {
                loop {
                    tokio::select! {
                        _ = stop_rx.changed() => break,
                        Ok(Some(conn)) = pc_server.accept() => {
                            tokio::spawn(async move {
                                if let Ok(Ok((mut send, mut recv))) =
                                    tokio::time::timeout(Duration::from_secs(2), conn.accept_bi()).await
                                {
                                    if let Ok(env) = read_envelope_frame(&mut recv, ime_p2p_quic::MAX_PROBE_ENVELOPE_BYTES).await {
                                        if env.kind == ime_p2p_quic::PROBE_PING_KIND {
                                            let ping: ime_p2p_quic::ProbePingV1 = serde_json::from_str(&env.body).unwrap();
                                            let pong = ime_p2p_quic::ProbePongV1 {
                                                client_ts_us: ping.client_ts_us,
                                                device_name: "Offline-401-PC".to_owned(),
                                                infer_benchmark_ms: 2,
                                                on_ac_power: true,
                                                has_neural: true,
                                                clipboard_sync_enabled: false,
                                                max_rank_candidate_chars: Some(MAX_RANK_CANDIDATE_CHARS as u8),
                                            };
                                            let reply = SyncEnvelope {
                                                kind: ime_p2p_quic::PROBE_PONG_KIND.to_owned(),
                                                revision: 1,
                                                body: serde_json::to_string(&pong).unwrap(),
                                            };
                                            let _ = write_envelope_frame_with_limit(&mut send, &reply, ime_p2p_quic::MAX_PROBE_ENVELOPE_BYTES).await;
                                            let _ = send.finish();
                                        }
                                    }
                                }
                                let _ = tokio::time::timeout(Duration::from_secs(3), conn.closed()).await;
                            });
                        }
                    }
                }
                pc_server.close();
            }
        });

        // Part A: Black-holed TCP server that accepts connections and NEVER responds!
        let bh_listener = rt.block_on(tokio::net::TcpListener::bind("127.0.0.1:0")).unwrap();
        let bh_url = format!("http://{}", bh_listener.local_addr().unwrap());
        let bh_task = rt.spawn({
            let mut stop_rx = stop_rx.clone();
            async move {
                let mut held = Vec::new();
                loop {
                    tokio::select! {
                        _ = stop_rx.changed() => break,
                        Ok((stream, _)) = bh_listener.accept() => {
                            held.push(stream);
                        }
                    }
                }
                drop(held);
            }
        });

        let l0_sock = rt.block_on(tokio::net::UdpSocket::bind("127.0.0.1:0")).unwrap();
        let l0_addr = l0_sock.local_addr().unwrap();
        let l0_state = Arc::new(Mutex::new(ime_p2p_quic::LanResponderState {
            lan_discovery_key: Some(lan_key),
            self_device_id: pc_uuid,
            quic_port: pc_quic_addr.port(),
        }));
        let l0_task = rt.spawn(ime_p2p_quic::run_lan_discovery_responder(
            l0_sock,
            l0_state,
            stop_rx.clone(),
        ));

        let mut blob = DeviceCredentialsBlob::new_unlinked(mob_uuid, &mob_id);
        blob.hub_base_url = bh_url.clone();
        blob.user_id = Some(uid);
        blob.device_token = Some(token);
        blob.lan_discovery_key = Some(lan_key);
        // Simulate a QR+Hub dual-paired PC (`hub_only = false`) to verify L0 includes it too!
        blob.trusted_peers
            .push(make_relay_test_peer(pc_uuid, "Offline-401-PC", &pc_id, false));

        let session = MobileImeSession::new(RunMode::SmartCollaborative).unwrap();
        session
            .configure_p2p_peer(blob.to_json_bytes().unwrap(), String::new())
            .unwrap();
        {
            let mut slot = session.p2p.lock().unwrap();
            let st = slot.as_mut().unwrap();
            test_seed_cloud_state(st, &sk, &bh_url, &p1);
            st.passport_refreshed_at_unix = 0; // force concurrent 24h refresh against black hole!
            st.fallback_relay_map_url = format!("{bh_url}/relay-map.json");
            st.enable_l0_lan_probe_in_test = true;
            st.test_l0_probe_dest = Some(l0_addr);
        }

        let t0 = Instant::now();
        assert!(
            session.wakeup_peer(),
            "L0 LAN must connect even when imehub + cloud /peers + fallback relay-map are TCP black-holed"
        );
        let elapsed_l0 = t0.elapsed();
        assert_eq!(session.active_peer_info().unwrap().channel, "LAN");
        assert!(
            elapsed_l0 < Duration::from_millis(600),
            "concurrent L0 LAN must NOT stall on 1500ms-4500ms black-holed cloud timeouts, took {elapsed_l0:?}"
        );

        // Part B: Cloud 401 during `dial_single_target` (`/relay/open` rejects stale `p1` with 401)
        // triggers `imehub /passport/refresh` (`p1 -> p2`) and retries inline so `wakeup_peer()` succeeds!
        let auth_listener = rt.block_on(tokio::net::TcpListener::bind("127.0.0.1:0")).unwrap();
        let auth_url = format!("http://{}", auth_listener.local_addr().unwrap());
        let (_, rm_env_auth) = test_make_signed_relay_map(&sk, "jp-auth-1", &auth_url, 2);
        let dir_wire_auth = ime_p2p_quic::PeerDirectoryWire {
            v: 1,
            uid: format_uuid(&uid),
            user_epoch: 1,
            dir_seq: 2,
            lan_discovery_key_b64: ime_p2p_quic::encode_b64url(&lan_key),
            issued_at: now_unix_secs(),
            devices: vec![
                ime_p2p_quic::PeerDirectoryDeviceWire {
                    device_id: format_uuid(&mob_uuid),
                    device_name: "Phone".to_owned(),
                    platform: "android".to_owned(),
                    can_serve_compute: false,
                    mldsa87_pubkey_b64: base64::engine::general_purpose::STANDARD.encode(mob_id.public_key_bytes()),
                    pubkey_sha384_hex: mob_id.fingerprint_sha384().iter().map(|b| format!("{b:02x}")).collect::<String>(),
                    passport_gen: 2,
                },
                ime_p2p_quic::PeerDirectoryDeviceWire {
                    device_id: format_uuid(&pc_uuid),
                    device_name: "Offline-401-PC".to_owned(),
                    platform: "windows".to_owned(),
                    can_serve_compute: true,
                    mldsa87_pubkey_b64: base64::engine::general_purpose::STANDARD.encode(pc_id.public_key_bytes()),
                    pubkey_sha384_hex: pc_id.fingerprint_sha384().iter().map(|b| format!("{b:02x}")).collect::<String>(),
                    passport_gen: 2,
                },
            ],
        };
        let dir_env_auth =
            ime_p2p_quic::sign_envelope(ime_p2p_quic::DOMAIN_PEER_DIRECTORY, &dir_wire_auth, &[&sk])
                .unwrap();

        let relay_401_hits = Arc::new(AtomicUsize::new(0));
        let refresh_hits = Arc::new(AtomicUsize::new(0));
        let peers_p2_hits = Arc::new(AtomicUsize::new(0));
        let auth_task = rt.spawn({
            let mut stop_rx = stop_rx.clone();
            let p2_srv = p2.clone();
            let mob_id_str = format_uuid(&mob_uuid);
            let pc_id_str = format_uuid(&pc_uuid);
            let pc_quic_str = pc_quic_addr.to_string();
            let relay_401_hits = Arc::clone(&relay_401_hits);
            let refresh_hits = Arc::clone(&refresh_hits);
            let peers_p2_hits = Arc::clone(&peers_p2_hits);
            async move {
                loop {
                    tokio::select! {
                        _ = stop_rx.changed() => break,
                        Ok((mut stream, _)) = auth_listener.accept() => {
                            let (req, _) = read_async_http_headers(&mut stream).await;
                            let first_line = req.lines().next().unwrap_or("");
                            let has_p2 = req.contains(&format!("Bearer {p2_srv}"));
                            let (status, body) = if first_line.contains("/api/v1/ime/relay/open") && !has_p2 {
                                relay_401_hits.fetch_add(1, Ordering::AcqRel);
                                (
                                    "401 Unauthorized",
                                    r#"{"error":{"code":"passport_expired","message":"expired"}}"#.to_owned(),
                                )
                            } else if first_line.contains("/api/v1/ime/passport/refresh") {
                                refresh_hits.fetch_add(1, Ordering::AcqRel);
                                (
                                    "200 OK",
                                    serde_json::json!({
                                        "passport": p2_srv,
                                        "passport_expires_at": "2027-01-12T00:00:00Z",
                                        "peer_directory": dir_env_auth,
                                        "relay_map": rm_env_auth,
                                    })
                                    .to_string(),
                                )
                            } else if first_line.contains("/api/v1/ime/peers") && has_p2 {
                                peers_p2_hits.fetch_add(1, Ordering::AcqRel);
                                (
                                    "200 OK",
                                    format!(
                                        r#"{{"self_device_id":"{mob_id_str}","node_id":"jp-auth-1","peers":[{{"device_id":"{pc_id_str}","lan_addrs":["{pc_quic_str}"],"ipv6_addrs":[],"nat_type":"cone","infer_benchmark_ms":2,"on_ac_power":true,"relay_id":"jp-auth-1","signal_ready":true,"updated_at":"2026-12-28T00:00:00Z"}}]}}"#
                                    ),
                                )
                            } else {
                                ("404 Not Found", "{}".to_owned())
                            };
                            let resp = format!(
                                "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                                body.len()
                            );
                            let _ = stream.write_all(resp.as_bytes()).await;
                            let _ = stream.flush().await;
                            let _ = stream.shutdown().await;
                        }
                    }
                }
            }
        });

        session.sleep_p2p();
        {
            let mut slot = session.p2p.lock().unwrap();
            let st = slot.as_mut().unwrap();
            st.hub_base_url = auth_url.clone();
            st.hub_client = None;
            st.client_keys = Arc::new(ks);
            test_seed_cloud_state(st, &sk, &auth_url, &p1);
            st.enable_l0_lan_probe_in_test = false;
            st.cached_lan_addrs.clear();
            // Warm cached cloud peer with relay-only target (Blocked peer skips STUN/punch and hits
            // `/relay/open` immediately with stale `p1` -> 401 -> inline refresh -> retry with `p2`!).
            st.cached_cloud_peers = Some((
                Instant::now(),
                vec![make_relay_test_entry(
                    pc_uuid,
                    "Offline-401-PC",
                    true,
                    true,
                    Vec::new(),
                    Vec::new(),
                    None,
                    NatType::Blocked,
                    &auth_url,
                )],
            ));
        }

        assert!(
            session.wakeup_peer(),
            "401 passport_expired during dial_single_target must refresh inline and succeed on the same wakeup"
        );
        assert_eq!(relay_401_hits.load(Ordering::Acquire), 1);
        assert_eq!(refresh_hits.load(Ordering::Acquire), 1);
        assert_eq!(peers_p2_hits.load(Ordering::Acquire), 1);

        session.sleep_p2p();
        drop(session);
        let _ = stop_tx.send(true);
        rt.block_on(async {
            let _ = tokio::time::timeout(Duration::from_secs(2), l0_task).await;
            let _ = tokio::time::timeout(Duration::from_secs(2), pc_task).await;
            let _ = tokio::time::timeout(Duration::from_secs(2), bh_task).await;
            let _ = tokio::time::timeout(Duration::from_secs(2), auth_task).await;
        });
        drop(rt);
    }

    #[test]
    #[ignore = "requires CNIME_TEST_ASSETS_DIR pointing to system.lexicon + lattice-lm.bin"]
    fn real_assets_batch2_t9_regression() {
        let dir = std::env::var("CNIME_TEST_ASSETS_DIR").expect("CNIME_TEST_ASSETS_DIR");
        let lex = format!("{dir}/system.lexicon");
        let lm = format!("{dir}/model-runtime/lattice-lm.bin");
        let session = MobileImeSession::new(RunMode::LocalOnly).expect("session");
        session
            .load_lexicon_files(lex, Some(lm))
            .expect("load real assets");

        // 1) `9448267436733426`: `#1 喜欢深色调`, `#2 习惯深色调`, `#4/#5` prefixes `喜欢`/`习惯`
        //    with `consumed_bytes == 6`, and ZERO `喜欢神色调` / `喜欢神色点` / `喜欢深色点` / `喜欢神色地从`.
        let r1 = session
            .decode_t9(Vec::new(), "9448267436733426".to_owned(), String::new(), 16)
            .expect("decode 喜欢深色调");
        assert_eq!(r1.candidates[0].text, "喜欢深色调");
        assert!(
            r1.candidates.iter().take(3).any(|c| c.text == "习惯深色调"),
            "习惯深色调 must be protected in top 3: {:?}",
            r1.candidates.iter().take(6).map(|c| &c.text).collect::<Vec<_>>()
        );
        for bad in ["喜欢神色调", "喜欢神色点", "喜欢深色点", "喜欢神色地从"] {
            assert!(
                !r1.candidates.iter().any(|c| c.text == bad),
                "noise candidate '{bad}' leaked into 9448267436733426: {:?}",
                r1.candidates.iter().map(|c| &c.text).collect::<Vec<_>>()
            );
        }
        assert!(
            r1.candidates
                .iter()
                .take(5)
                .any(|c| c.text == "喜欢" && c.consumed_bytes == 6),
            "stratified early prefix `喜欢` (consumed=6) missing from #1..#5"
        );

        // 2) `26989445426`: first-screen `#4/#5` surfaces `按需` (`consumed_bytes == 4`), duplicate
        //    `暗物质*` dangling variants capped `<= 1`, and after learning `按需直连` once, BOTH
        //    `26989445426` and jianpin `2995` immediately put `按需直连` at `#1` while preserving `#2..`.
        let r2 = session
            .decode_t9(Vec::new(), "26989445426".to_owned(), String::new(), 16)
            .expect("decode 26989445426");
        assert!(
            r2.candidates
                .iter()
                .take(5)
                .any(|c| c.text == "按需" && c.consumed_bytes == 4),
            "stratified early prefix `按需` (consumed=4) missing from #1..#5: {:?}",
            r2.candidates.iter().take(6).map(|c| (&c.text, c.consumed_bytes)).collect::<Vec<_>>()
        );
        let awz_dangling = r2
            .candidates
            .iter()
            .filter(|c| c.consumed_bytes == 0 && c.text.starts_with("暗物质") && c.text.chars().count() == 4)
            .count();
        assert!(
            awz_dangling <= 2,
            "excessive 暗物质* variants leaked: {awz_dangling}"
        );

        // 3) `27`: zero-initial vowel `a` + expanded initials recall `安全` (`an quan`).
        let r_27 = session
            .decode_t9(Vec::new(), "27".to_owned(), String::new(), 16)
            .expect("decode 27");
        assert!(
            r_27.candidates
                .iter()
                .any(|c| c.text == "安全" && c.consumed_bytes == 0),
            "27 jianpin failed to recall `安全`: {:?}",
            r_27.candidates.iter().map(|c| &c.text).collect::<Vec<_>>()
        );

        // 4) `9448263269482647664`: `喜欢淡妆容` protected.
        let r_dzr = session
            .decode_t9(
                Vec::new(),
                "9448263269482647664".to_owned(),
                String::new(),
                16,
            )
            .expect("decode 喜欢淡妆容");
        assert!(
            r_dzr.candidates.iter().any(|c| c.text == "喜欢淡妆容"),
            "喜欢淡妆容 must be protected: {:?}",
            r_dzr.candidates.iter().map(|c| &c.text).collect::<Vec<_>>()
        );

        // 5) `32382698946`: `打断语音` in top 3, `发短语音` recalled, `发端于*` capped `<= 1`.
        let r_fdyy = session
            .decode_t9(Vec::new(), "32382698946".to_owned(), String::new(), 16)
            .expect("decode 发短语音");
        let fdy_count = r_fdyy
            .candidates
            .iter()
            .filter(|c| c.consumed_bytes == 0 && c.text.starts_with("发端于"))
            .count();
        assert!(
            fdy_count <= 1,
            "发端于* dangling family must be capped <= 1, got {fdy_count}"
        );
        assert!(
            r_fdyy.candidates.iter().take(3).any(|c| c.text == "打断语音"),
            "打断语音 missing from top 3"
        );
        assert!(
            r_fdyy.candidates.iter().any(|c| c.text == "发短语音"),
            "发短语音 missing from recall window"
        );

        // 6) `9466426`: `#1 新年`, ZERO uncovered competing 1+1 (`中按`, `中暗`, `钟波`).
        let r_xn = session
            .decode_t9(Vec::new(), "9466426".to_owned(), String::new(), 16)
            .expect("decode 新年");
        assert_eq!(r_xn.candidates[0].text, "新年");
        for bad in ["中按", "中暗", "钟波", "仲胺"] {
            assert!(
                !r_xn.candidates.iter().any(|c| c.text == bad),
                "noise '{bad}' leaked into 9466426"
            );
        }

        // 7) Post-learning `按需直连`: immediate `#1` on BOTH `26989445426` AND `2995` while
        //    preserving `#2..` normal sentences!
        assert!(session.record_composed_term(
            InputFieldClass::Normal,
            "按需直连".to_owned(),
            "an xu zhi lian".to_owned(),
        ));
        let r2_after = session
            .decode_t9(Vec::new(), "26989445426".to_owned(), String::new(), 16)
            .expect("decode 26989445426 after learn");
        assert_eq!(r2_after.candidates[0].text, "按需直连");
        assert!(
            r2_after.candidates.iter().skip(1).any(|c| c.text == "按需之间"),
            "learning 按需直连 must preserve #2.. normal sentences"
        );
        let r_2995_after = session
            .decode_t9(Vec::new(), "2995".to_owned(), String::new(), 16)
            .expect("decode 2995 after learn");
        assert_eq!(r_2995_after.candidates[0].text, "按需直连");
        assert!(
            r_2995_after.candidates.iter().skip(1).any(|c| c.text == "不一样了"),
            "learning 按需直连 must preserve #2.. jianpin sentences on 2995"
        );
    }

    #[test]
    fn auto_crdt_sync_skips_unconnected_local_only_and_relay_while_syncing_direct_and_reusing_relay_conn() {
        use tokio::io::AsyncWriteExt as _;
        use tokio::net::tcp::{OwnedReadHalf, OwnedWriteHalf};
        use tokio::sync::mpsc;

        // 1. LocalOnly mode and unconfigured P2P must short-circuit to SkippedNotDirect.
        let session_local = MobileImeSession::new(RunMode::LocalOnly).unwrap();
        assert_eq!(
            session_local.sync_user_data_auto_direct_only().unwrap(),
            AutoCrdtSyncOutcomeFfi::SkippedNotDirect
        );

        let session_unconn = MobileImeSession::new(RunMode::SmartCollaborative).unwrap();
        assert_eq!(
            session_unconn.sync_user_data_auto_direct_only().unwrap(),
            AutoCrdtSyncOutcomeFfi::SkippedNotDirect
        );

        // 2. Direct LAN connection: unconnected skips (never dials), live direct syncs!
        let rt = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()
            .unwrap();
        let pc_id = MlDsa87Identity::generate().unwrap();
        let mob_id = MlDsa87Identity::generate().unwrap();
        let server = {
            let _g = rt.enter();
            ime_p2p_quic::P2pServer::bind(
                SocketAddr::from((Ipv4Addr::LOCALHOST, 0)),
                &pc_id,
                TrustPolicy::PinnedPubkeys(vec![mob_id.public_key_array()]),
            )
            .unwrap()
        };
        let server_addr = server.local_addr().unwrap();
        let crdt_streams_seen = Arc::new(AtomicU64::new(0));
        let crdt_seen_srv = Arc::clone(&crdt_streams_seen);
        let server_user_data = Arc::new(Mutex::new(UserData::default()));
        let srv_ud_handle = Arc::clone(&server_user_data);

        let srv_task = rt.spawn(async move {
            while let Ok(Some(accepted)) = server.accept_classified().await {
                let conn = accepted.conn;
                let crdt_seen = Arc::clone(&crdt_seen_srv);
                let ud = Arc::clone(&srv_ud_handle);
                tokio::spawn(async move {
                    while let Ok((mut send, mut recv)) = conn.accept_bi().await {
                        let Ok(env) = read_envelope_frame(&mut recv, MAX_SYNC_ENVELOPE_BYTES).await
                        else {
                            break;
                        };
                        if env.kind == ime_p2p_quic::PROBE_PING_KIND {
                            let ping: ime_p2p_quic::ProbePingV1 =
                                serde_json::from_str(&env.body).unwrap();
                            let pong = ime_p2p_quic::ProbePongV1 {
                                client_ts_us: ping.client_ts_us,
                                device_name: "TestPC".to_owned(),
                                infer_benchmark_ms: 4,
                                on_ac_power: true,
                                has_neural: true,
                                clipboard_sync_enabled: false,
                                max_rank_candidate_chars: Some(MAX_RANK_CANDIDATE_CHARS as u8),
                            };
                            let _ = write_envelope_frame(
                                &mut send,
                                &SyncEnvelope {
                                    kind: ime_p2p_quic::PROBE_PONG_KIND.to_owned(),
                                    revision: 1,
                                    body: serde_json::to_string(&pong).unwrap(),
                                },
                            )
                            .await;
                            let _ = send.finish();
                        } else if env.kind == "sync.userdata.chunk.v2"
                            || env.kind == "sync.userdata.done.v2"
                        {
                            crdt_seen.fetch_add(1, Ordering::SeqCst);
                            let mut chunks: Vec<Vec<u8>> = Vec::new();
                            let mut cur = env;
                            loop {
                                if cur.kind == "sync.userdata.chunk.v2" {
                                    let item: UserDataSyncChunkV2 =
                                        serde_json::from_str(&cur.body).unwrap();
                                    chunks.push(BASE64_STD.decode(item.chunk_b64.trim()).unwrap());
                                    cur = read_envelope_frame(&mut recv, MAX_SYNC_ENVELOPE_BYTES)
                                        .await
                                        .unwrap();
                                } else {
                                    break;
                                }
                            }
                            let changed = {
                                let mut g = ud.lock().unwrap();
                                g.apply_sync_chunks(&chunks).unwrap()
                            };
                            let done_ack = UserDataSyncAckDoneV2 {
                                changed,
                                chunk_count: 0,
                            };
                            let _ = write_envelope_frame(
                                &mut send,
                                &SyncEnvelope {
                                    kind: "sync.userdata.ack_done.v2".to_owned(),
                                    revision: 2,
                                    body: serde_json::to_string(&done_ack).unwrap(),
                                },
                            )
                            .await;
                            let _ = send.finish();
                        }
                    }
                });
            }
        });

        let session = MobileImeSession::new(RunMode::SmartCollaborative).unwrap();
        let mut lan_blob = DeviceCredentialsBlob::new_unlinked([0x09; 16], &mob_id);
        lan_blob
            .trusted_peers
            .push(make_relay_test_peer([0x19; 16], "TestPC", &pc_id, false));
        session
            .configure_p2p_peer(lan_blob.to_json_bytes().unwrap(), server_addr.to_string())
            .unwrap();
        assert!(session.record_composed_term(
            InputFieldClass::Normal,
            "直连同步词".to_owned(),
            "zhi lian tong bu ci".to_owned(),
        ));

        // Peer configured, NOT yet connected -> auto direct-only MUST skip without dialing!
        assert_eq!(
            session.sync_user_data_auto_direct_only().unwrap(),
            AutoCrdtSyncOutcomeFfi::SkippedNotDirect
        );
        assert!(session.active_peer_info().is_none());
        assert_eq!(crdt_streams_seen.load(Ordering::SeqCst), 0);

        // Warm up direct LAN connection, then auto direct-only MUST sync!
        assert!(session.wakeup_peer());
        assert_eq!(
            session.active_peer_info().unwrap().channel,
            "LAN"
        );
        assert_eq!(
            session.sync_user_data_auto_direct_only().unwrap(),
            AutoCrdtSyncOutcomeFfi::SyncedChanged
        );
        assert_eq!(crdt_streams_seen.load(Ordering::SeqCst), 1);
        assert_eq!(
            session.sync_user_data_auto_direct_only().unwrap(),
            AutoCrdtSyncOutcomeFfi::SyncedUnchanged
        );
        assert_eq!(crdt_streams_seen.load(Ordering::SeqCst), 2);

        // Post-export TOCTOU check: switching to RunMode::LocalOnly during chunk export
        // (even while the direct LAN P2pConnection is still live) MUST abort with zero I/O!
        assert_eq!(
            session
                .sync_user_data_auto_direct_only_with_hook(|| {
                    session.set_run_mode(RunMode::LocalOnly);
                })
                .unwrap(),
            AutoCrdtSyncOutcomeFfi::SkippedNotDirect
        );
        assert_eq!(
            crdt_streams_seen.load(Ordering::SeqCst),
            2,
            "switching to LocalOnly during CRDT export must send 0 streams"
        );
        drop(session);

        // 3. Tier-4 Virtual Relay connection (198.18.0.0/15 + "RELAY") + single-TCP Keep-Alive
        //    reuse from `POST /relay/open` -> `GET /relay` Upgrade!
        let sk = ime_p2p_quic::ClientSigningKey::generate("ck-auto-crdt").unwrap();
        let pc_uuid = [0xAB; 16];
        let token = [0x51; DEVICE_TOKEN_BYTES];
        let passport = test_make_passport("auto-crdt", now_unix_secs() + 86_400 * 10);
        let session_id = "AutoCrdtRelaySess_0123456789abcdefghijklmno";
        assert_eq!(session_id.len(), 43);

        let listener = rt.block_on(tokio::net::TcpListener::bind("127.0.0.1:0")).unwrap();
        let hub_url = format!("http://{}", listener.local_addr().unwrap());
        let (stop_tx, stop_rx) = tokio::sync::watch::channel(false);
        let (pc_to_mob_tx, pc_to_mob_rx) = mpsc::channel::<Vec<u8>>(128);
        let (mob_to_pc_tx, mob_to_pc_rx) = mpsc::channel::<Vec<u8>>(128);
        let (ready_tx, ready_rx) = tokio::sync::watch::channel(false);
        let peer_joined_count = Arc::new(AtomicU64::new(0));
        let mob_relay_tcp_accepts = Arc::new(AtomicU64::new(0));
        let mob_relay_accepts_srv = Arc::clone(&mob_relay_tcp_accepts);

        let hub_task = rt.spawn({
            let mut stop_rx = stop_rx;
            let peer_joined_count = Arc::clone(&peer_joined_count);
            let mut pc_rx_slot = Some(mob_to_pc_rx);
            let mut mob_rx_slot = Some(pc_to_mob_rx);
            async move {
                loop {
                    tokio::select! {
                        _ = stop_rx.changed() => break,
                        Ok((mut stream, _)) = listener.accept() => {
                            let peer_joined = Arc::clone(&peer_joined_count);
                            let ready_tx_i = ready_tx.clone();
                            let mut ready_rx_i = ready_rx.clone();
                            let p2m = pc_to_mob_tx.clone();
                            let m2p = mob_to_pc_tx.clone();
                            let (mut hdrs, _) = read_async_http_headers(&mut stream).await;
                            if hdrs.contains("/api/v1/ime/peers") {
                                let body = format!(
                                    r#"{{"self_device_id":"11111111-1111-1111-1111-111111111111","node_id":"jp-test-1","peers":[{{"device_id":"{}","lan_addrs":[],"ipv6_addrs":[],"stun_ipv4":"","nat_type":"blocked","infer_benchmark_ms":4,"on_ac_power":true,"relay_id":"jp-test-1","signal_ready":true,"updated_at":"2026-12-29T00:00:00Z"}}]}}"#,
                                    format_uuid(&pc_uuid)
                                );
                                let resp = format!(
                                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                                    body.len()
                                );
                                let _ = stream.write_all(resp.as_bytes()).await;
                                continue;
                            }
                            if hdrs.contains("/api/v1/ime/relay/open") {
                                // Count mobile's Keep-Alive connection and read the Upgrade on THE SAME stream!
                                mob_relay_accepts_srv.fetch_add(1, Ordering::SeqCst);
                                assert!(
                                    hdrs.to_ascii_lowercase().contains("connection: keep-alive"),
                                    "ime-ffi relay_fut must send Connection: keep-alive on /relay/open"
                                );
                                let body = format!(
                                    r#"{{"session_id":"{session_id}","relay_id":"jp-test-1","ws_path":"/api/v1/ime/relay?session={session_id}","max_frame_bytes":2048,"pair_timeout_s":10,"idle_timeout_s":60,"max_lifetime_s":1800}}"#
                                );
                                let resp = format!(
                                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{body}",
                                    body.len()
                                );
                                let _ = stream.write_all(resp.as_bytes()).await;
                                // Immediately read GET /api/v1/ime/relay Upgrade on the SAME TcpStream!
                                let (hdrs2, _) = read_async_http_headers(&mut stream).await;
                                hdrs = hdrs2;
                            }
                            if !hdrs.contains("/api/v1/ime/relay?session=") {
                                continue;
                            }
                            let accept = ws_accept_from_request(&hdrs);
                            let idx = peer_joined.fetch_add(1, Ordering::AcqRel);
                            let (out_tx, mut in_rx): (mpsc::Sender<Vec<u8>>, mpsc::Receiver<Vec<u8>>) =
                                if idx == 0 {
                                    (p2m, pc_rx_slot.take().unwrap())
                                } else {
                                    (m2p, mob_rx_slot.take().unwrap())
                                };
                            let mut resp = format!(
                                "HTTP/1.1 101 Switching Protocols\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Accept: {accept}\r\n\r\n"
                            )
                            .into_bytes();
                            let coalesce_ready = idx == 1;
                            if coalesce_ready {
                                resp.extend_from_slice(&encode_ws_server_frame(
                                    0x01,
                                    br#"{"event":"ready"}"#,
                                ));
                                let _ = ready_tx_i.send(true);
                            }
                            let _ = stream.write_all(&resp).await;
                            let (mut r_half, mut w_half): (OwnedReadHalf, OwnedWriteHalf) =
                                stream.into_split();
                            tokio::spawn(async move {
                                if !coalesce_ready {
                                    while !*ready_rx_i.borrow_and_update() {
                                        if ready_rx_i.changed().await.is_err() {
                                            return;
                                        }
                                    }
                                    let frame = encode_ws_server_frame(0x01, br#"{"event":"ready"}"#);
                                    let _ = w_half.write_all(&frame).await;
                                }
                                let writer = tokio::spawn(async move {
                                    while let Some(pkt) = in_rx.recv().await {
                                        let frame = encode_ws_server_frame(0x02, &pkt);
                                        if w_half.write_all(&frame).await.is_err() {
                                            break;
                                        }
                                    }
                                });
                                while let Some((op, payload)) = read_ws_client_frame(&mut r_half).await {
                                    if op == 0x02 {
                                        let _ = out_tx.send(payload).await;
                                    } else if op == 0x08 {
                                        break;
                                    }
                                }
                                writer.abort();
                            });
                        }
                    }
                }
            }
        });

        // Connect PC side into the relay slot over a dedicated P2pServer.
        let pc_relay_server = {
            let _g = rt.enter();
            ime_p2p_quic::P2pServer::bind(
                SocketAddr::from((Ipv4Addr::LOCALHOST, 0)),
                &pc_id,
                TrustPolicy::PinnedPubkeys(vec![mob_id.public_key_array()]),
            )
            .unwrap()
        };
        let pc_relay_crdt_seen = Arc::new(AtomicU64::new(0));
        let pc_relay_crdt_srv = Arc::clone(&pc_relay_crdt_seen);
        let pc_relay_ud = Arc::new(Mutex::new(UserData::default()));
        let pc_relay_ud_srv = Arc::clone(&pc_relay_ud);
        let pc_relay_mux = pc_relay_server.stun_mux().clone();
        let pc_relay_slot = pc_relay_mux.allocate_relay_slot().unwrap();
        let pc_ws_path = format!("/api/v1/ime/relay?session={session_id}");
        let pc_ws = rt
            .block_on(RelayWsConn::connect_with_timeout(
                &hub_url,
                &pc_ws_path,
                &passport,
                Duration::from_secs(3),
            ))
            .unwrap();
        let (_pc_cancel_tx, pc_cancel_rx) = tokio::sync::watch::channel(false);
        let _pc_bridge = rt.block_on(async {
            spawn_relay_bridge(pc_relay_mux, pc_relay_slot, pc_ws, pc_cancel_rx)
        });
        let pc_relay_accept_task = rt.spawn(async move {
            while let Ok(Some(accepted)) = pc_relay_server.accept_classified().await {
                let conn = accepted.conn;
                let seen = Arc::clone(&pc_relay_crdt_srv);
                let ud = Arc::clone(&pc_relay_ud_srv);
                tokio::spawn(async move {
                    while let Ok((mut send, mut recv)) = conn.accept_bi().await {
                        let Ok(env) = read_envelope_frame(&mut recv, MAX_SYNC_ENVELOPE_BYTES).await
                        else {
                            break;
                        };
                        if env.kind == ime_p2p_quic::PROBE_PING_KIND {
                            let ping: ime_p2p_quic::ProbePingV1 =
                                serde_json::from_str(&env.body).unwrap();
                            let pong = ime_p2p_quic::ProbePongV1 {
                                client_ts_us: ping.client_ts_us,
                                device_name: "RelayPC".to_owned(),
                                infer_benchmark_ms: 4,
                                on_ac_power: true,
                                has_neural: true,
                                clipboard_sync_enabled: false,
                                max_rank_candidate_chars: Some(MAX_RANK_CANDIDATE_CHARS as u8),
                            };
                            let _ = write_envelope_frame(
                                &mut send,
                                &SyncEnvelope {
                                    kind: ime_p2p_quic::PROBE_PONG_KIND.to_owned(),
                                    revision: 1,
                                    body: serde_json::to_string(&pong).unwrap(),
                                },
                            )
                            .await;
                            let _ = send.finish();
                        } else if env.kind == "sync.userdata.chunk.v2"
                            || env.kind == "sync.userdata.done.v2"
                        {
                            seen.fetch_add(1, Ordering::SeqCst);
                            let mut chunks: Vec<Vec<u8>> = Vec::new();
                            let mut cur = env;
                            loop {
                                if cur.kind == "sync.userdata.chunk.v2" {
                                    let item: UserDataSyncChunkV2 =
                                        serde_json::from_str(&cur.body).unwrap();
                                    chunks.push(BASE64_STD.decode(item.chunk_b64.trim()).unwrap());
                                    cur = read_envelope_frame(&mut recv, MAX_SYNC_ENVELOPE_BYTES)
                                        .await
                                        .unwrap();
                                } else {
                                    break;
                                }
                            }
                            let changed = ud.lock().unwrap().apply_sync_chunks(&chunks).unwrap();
                            let done_ack = UserDataSyncAckDoneV2 {
                                changed,
                                chunk_count: 0,
                            };
                            let _ = write_envelope_frame(
                                &mut send,
                                &SyncEnvelope {
                                    kind: "sync.userdata.ack_done.v2".to_owned(),
                                    revision: 2,
                                    body: serde_json::to_string(&done_ack).unwrap(),
                                },
                            )
                            .await;
                            let _ = send.finish();
                        }
                    }
                });
            }
        });

        let relay_session = MobileImeSession::new(RunMode::SmartCollaborative).unwrap();
        let mut blob = DeviceCredentialsBlob::new_unlinked([0x11; 16], &mob_id);
        blob.hub_base_url = hub_url.clone();
        blob.device_token = Some(token);
        blob.user_id = Some([0x22; 16]);
        blob.trusted_peers
            .push(make_relay_test_peer(pc_uuid, "RelayPC", &pc_id, true));
        relay_session
            .configure_p2p_peer(blob.to_json_bytes().unwrap(), String::new())
            .unwrap();
        {
            let mut slot = relay_session.p2p.lock().unwrap();
            let st = slot.as_mut().unwrap();
            test_seed_cloud_state(st, &sk, &hub_url, &passport);
            st.peer_directory_peers = blob.trusted_peers.clone();
            st.rebuild_trust_state_from_peers();
            st.enable_l0_lan_probe_in_test = false;
            st.cached_cloud_peers = Some((
                Instant::now(),
                vec![make_relay_test_entry(
                    pc_uuid,
                    "RelayPC",
                    true,
                    true,
                    Vec::new(),
                    Vec::new(),
                    None,
                    NatType::Blocked,
                    &hub_url,
                )],
            ));
        }
        assert!(relay_session.record_composed_term(
            InputFieldClass::Normal,
            "中继词条".to_owned(),
            "zhong ji ci tiao".to_owned(),
        ));

        // Wakeup connects via Tier-4 RELAY over a SINGLE reused Keep-Alive TCP connection!
        assert!(relay_session.wakeup_peer());
        assert_eq!(
            relay_session.active_peer_info().unwrap().channel,
            "RELAY"
        );
        assert_eq!(
            mob_relay_tcp_accepts.load(Ordering::SeqCst),
            1,
            "ime-ffi relay_fut must complete POST /relay/open -> GET /relay Upgrade on 1 TCP connection"
        );

        // Automatic CRDT sync MUST skip on RELAY with ZERO bi-streams / ZERO bytes sent!
        assert_eq!(
            relay_session.sync_user_data_auto_direct_only().unwrap(),
            AutoCrdtSyncOutcomeFfi::SkippedNotDirect
        );
        assert_eq!(pc_relay_crdt_seen.load(Ordering::SeqCst), 0);

        // Defense-in-depth: even if `active_peer.channel` were spoofed to "LAN", `active_relay`
        // AND `198.18.0.0/15` remote IP MUST STILL block auto CRDT sync!
        {
            let mut slot = relay_session.p2p.lock().unwrap();
            let st = slot.as_mut().unwrap();
            assert!(is_virtual_relay_ip(st.conn.as_ref().unwrap().remote_address().ip()));
            st.active_peer.as_mut().unwrap().channel = "LAN".to_owned();
            assert!(st.live_direct_connection().is_none());
            st.active_peer.as_mut().unwrap().channel = "RELAY".to_owned();
        }
        assert_eq!(
            relay_session.sync_user_data_auto_direct_only().unwrap(),
            AutoCrdtSyncOutcomeFfi::SkippedNotDirect
        );
        assert_eq!(pc_relay_crdt_seen.load(Ordering::SeqCst), 0);

        // Manual `sync_user_data_now()` MUST still work over RELAY!
        assert!(relay_session.sync_user_data_now().unwrap());
        assert_eq!(pc_relay_crdt_seen.load(Ordering::SeqCst), 1);

        drop(relay_session);
        let _ = stop_tx.send(true);
        srv_task.abort();
        pc_relay_accept_task.abort();
        hub_task.abort();
    }

    #[test]
    fn track_a_v2_weight_soft_folding_26key_isolation_and_bos_safe_lone_3char() {
        assert_eq!(neural_rank_weight_for_model("cnime-host-neural", "1"), Some(1.15));
        assert_eq!(
            neural_rank_weight_for_model("cnime-host-neural-v2", "2-w1.85"),
            Some(1.85)
        );
        assert_eq!(
            neural_rank_weight_for_model("cnime-host-neural-v2", "2-w2.10"),
            Some(2.10)
        );
        assert_eq!(
            neural_rank_weight_for_model("cnime-host-neural-v2", "unknown"),
            Some(1.85)
        );
        assert_eq!(neural_rank_weight_for_model("cnime-host-neural-v99", "9"), None);
        assert_eq!(neural_rank_weight_for_model("cnime-host-lm", "1"), None);

        // 4-syllable T9 pool testing:
        // - v2 weight 1.85 exact NL recovery;
        // - T9 multi-word full-coverage threshold 6.0 nats (`drop = 5.5` survives, `drop = 6.2` soft-folds);
        // - 26-key physical isolation (`is_t9: false, is_full_coverage: true`) 100% exempt even at drop = 9.0;
        // - BOS-safe lone 3-char cross-length soft-folding in 4-syllable T9 pool (`syllables = 3 < 4`);
        // - Zero hard deletion (every candidate preserved).
        let local = vec![
            "基础此举".to_owned(), // 0: locked #1 (syl=4)
            "基础词库".to_owned(), // 1: PC #1 (syl=4, nl=-8.0 -> -2.0/char)
            "满覆存活".to_owned(), // 2: T9 full_cov, drop=5.5 < 6.0 -> MUST stay high-conf
            "满覆软折".to_owned(), // 3: T9 full_cov, drop=6.2 >= 6.0 -> MUST soft-fold
            "全拼豁免".to_owned(), // 4: 26-key full_cov, drop=9.0 -> MUST stay high-conf
            "加坏疽".to_owned(),   // 5: lone 3-char T9 non-full-cov (syl=3 < dom=4), nl=-13.0 (drop = -2*3 - (-13) = 7.0 >= 5.0) -> MUST soft-fold
        ];
        let mut sent = HashMap::new();
        for i in 0..local.len() {
            sent.insert(i, -(i as f32) * 0.1);
        }
        let mut meta = HashMap::new();
        meta.insert(
            "基础此举".to_owned(),
            CandidateStructMeta {
                is_whole: false,
                is_full_coverage: true,
                is_personal: false,
                is_t9: true,
                syllables: 4,
            },
        );
        meta.insert(
            "基础词库".to_owned(),
            CandidateStructMeta {
                is_whole: false,
                is_full_coverage: true,
                is_personal: false,
                is_t9: true,
                syllables: 4,
            },
        );
        meta.insert(
            "满覆存活".to_owned(),
            CandidateStructMeta {
                is_whole: false,
                is_full_coverage: true,
                is_personal: false,
                is_t9: true,
                syllables: 4,
            },
        );
        meta.insert(
            "满覆软折".to_owned(),
            CandidateStructMeta {
                is_whole: false,
                is_full_coverage: true,
                is_personal: false,
                is_t9: true,
                syllables: 4,
            },
        );
        meta.insert(
            "全拼豁免".to_owned(),
            CandidateStructMeta {
                is_whole: false,
                is_full_coverage: true,
                is_personal: false,
                is_t9: false,
                syllables: 4,
            },
        );
        meta.insert(
            "加坏疽".to_owned(),
            CandidateStructMeta {
                is_whole: false,
                is_full_coverage: false,
                is_personal: false,
                is_t9: true,
                syllables: 3,
            },
        );

        let mk_v2 = |idx: usize, nl: f32| sent[&idx] + 1.85 * nl;
        let resp_v2 = DetailedRankResponse {
            context_epoch: 3,
            generation: 7,
            model_id: "cnime-host-neural-v2".to_owned(),
            model_version: "2-w1.85".to_owned(),
            scored_candidates: vec![
                (1, local[1].clone(), mk_v2(1, -8.0)),
                (0, local[0].clone(), mk_v2(0, -10.5)),
                (5, local[5].clone(), mk_v2(5, -13.0)),
                (2, local[2].clone(), mk_v2(2, -13.5)),
                (3, local[3].clone(), mk_v2(3, -14.2)),
                (4, local[4].clone(), mk_v2(4, -17.0)),
            ],
        };
        let fused = MobileImeSession::fuse_remote_detailed_stable(
            &local, &sent, false, &resp_v2, &meta, 16, 3, 7, false,
        );
        assert_eq!(fused.candidates.len(), local.len(), "lossless soft-folding");
        let high: Vec<&str> = fused
            .candidates
            .iter()
            .filter(|c| !c.is_low_confidence)
            .map(|c| c.text.as_str())
            .collect();
        let low: Vec<&str> = fused
            .candidates
            .iter()
            .filter(|c| c.is_low_confidence)
            .map(|c| c.text.as_str())
            .collect();
        assert_eq!(high, vec!["基础此举", "基础词库", "满覆存活", "全拼豁免"]);
        assert_eq!(low, vec!["加坏疽", "满覆软折"]);

        // Unknown model_id must fail-closed: reorder still works, zero soft-folding.
        let mut unknown_resp = resp_v2.clone();
        unknown_resp.model_id = "cnime-host-neural-v99".to_owned();
        let unknown_fused = MobileImeSession::fuse_remote_detailed_stable(
            &local,
            &sent,
            false,
            &unknown_resp,
            &meta,
            16,
            3,
            7,
            false,
        );
        assert!(unknown_fused.candidates.iter().all(|c| !c.is_low_confidence));
        assert_eq!(unknown_fused.candidates[1].text, "基础词库");

        // Normal 3-syllable T9 pool (`dominant_syllables == 3`): lone 3-char candidate MUST NOT
        // be falsely soft-folded by cross-length BOS scaling even if a 4-char peer has better per-char NL.
        let local3 = vec!["三字主".to_owned(), "四字高分".to_owned(), "孤立三".to_owned()];
        let sent3 = HashMap::from([(0, 0.0_f32), (1, -0.5_f32), (2, -1.0_f32)]);
        let meta3 = HashMap::from([
            (
                "三字主".to_owned(),
                CandidateStructMeta {
                    is_whole: true,
                    is_full_coverage: true,
                    is_personal: false,
                    is_t9: true,
                    syllables: 3,
                },
            ),
            (
                "四字高分".to_owned(),
                CandidateStructMeta {
                    is_whole: false,
                    is_full_coverage: true,
                    is_personal: false,
                    is_t9: true,
                    syllables: 4,
                },
            ),
            (
                "孤立三".to_owned(),
                CandidateStructMeta {
                    is_whole: false,
                    is_full_coverage: false,
                    is_personal: false,
                    is_t9: true,
                    syllables: 3,
                },
            ),
        ]);
        // Only "孤立三" (len 3) and "四字高分" (len 4) are scored (`count_by_len[3] == 1`).
        let resp3 = DetailedRankResponse {
            context_epoch: 4,
            generation: 1,
            model_id: "cnime-host-neural-v2".to_owned(),
            model_version: "2-w1.85".to_owned(),
            scored_candidates: vec![
                (1, "四字高分".to_owned(), sent3[&1] + 1.85 * -4.0), // -1.0/char
                (2, "孤立三".to_owned(), sent3[&2] + 1.85 * -10.0), // cross-len drop would be 7.0 if mis-enabled
            ],
        };
        let fused3 = MobileImeSession::fuse_remote_detailed_stable(
            &local3, &sent3, false, &resp3, &meta3, 12, 4, 1, false,
        );
        assert!(
            fused3.candidates.iter().all(|c| !c.is_low_confidence),
            "normal 3-syllable pool must not trigger lone 3-char cross-length folding: {:?}",
            fused3.candidates
        );
    }

    #[test]
    fn track_a_peer_max_chars_negotiation_overlong_lead_short_circuit_and_safe001_password() {
        let session = MobileImeSession::new(RunMode::SmartCollaborative).expect("session");
        assert_eq!(
            session.effective_peer_max_rank_candidate_chars(),
            MAX_RANK_CANDIDATE_CHARS
        );

        // Modern 12-char candidates encode cleanly when peer supports 12 chars.
        let cands_10 = vec![
            "一二三四五六七八九十".to_owned(),
            "甲乙丙丁戊己庚辛壬癸".to_owned(),
        ];
        let prep_modern = session
            .prepare_remote_rank_request_detailed(
                InputFieldClass::Normal,
                1,
                1,
                "yi er san si wu liu qi ba jiu shi".to_owned(),
                String::new(),
                cands_10.clone(),
                None,
                false,
            )
            .expect("prepare modern");
        assert!(
            prep_modern.is_some(),
            "10-char candidates must encode when MAX_RANK_CANDIDATE_CHARS == {MAX_RANK_CANDIDATE_CHARS}"
        );

        // Simulate legacy peer negotiated via ProbePongV1 (`max_rank_candidate_chars == None` -> 8).
        let mob_id = MlDsa87Identity::generate().unwrap();
        let peer_id = MlDsa87Identity::generate().unwrap();
        let mut blob = DeviceCredentialsBlob::new_unlinked([0x51; 16], &mob_id);
        blob.trusted_peers.push(TrustedPeer {
            device_id: [0x52; 16],
            device_name: "LegacyPC".to_owned(),
            platform: PlatformKind::Windows,
            can_serve_compute: true,
            pubkey_sha384: sha384_bytes(peer_id.public_key_bytes()).to_vec(),
            mldsa87_pubkey: peer_id.public_key_bytes().to_vec(),
            mdns_secret: None,
            hub_only: false,
        });
        let creds = blob.to_json_bytes().unwrap();
        session
            .configure_p2p_peer(creds, "127.0.0.1:4433".to_owned())
            .unwrap();
        {
            let mut slot = session.p2p.lock().unwrap();
            slot.as_mut().unwrap().peer_max_rank_candidate_chars =
                Some(LEGACY_PEER_MAX_RANK_CANDIDATE_CHARS);
        }
        assert_eq!(session.effective_peer_max_rank_candidate_chars(), 8);

        // Lead #1 has 10 chars (> legacy 8) while #2/#3 are shorter 4-char noise:
        // MUST short-circuit to Ok(None) (no timeout, no shorter noise promotion).
        let mixed_overlong_lead = vec![
            "一二三四五六七八九十".to_owned(),
            "短噪一词".to_owned(),
            "短噪二词".to_owned(),
        ];
        assert!(
            session
                .prepare_remote_rank_request_detailed(
                    InputFieldClass::Normal,
                    1,
                    2,
                    "yi er san si wu liu qi ba jiu shi".to_owned(),
                    String::new(),
                    mixed_overlong_lead.clone(),
                    None,
                    false,
                )
                .unwrap()
                .is_none(),
            "overlong #1 against legacy 8-char peer must short-circuit locally"
        );
        let fallback = session
            .request_remote_rerank_stable(
                InputFieldClass::Normal,
                1,
                2,
                "yi er san si wu liu qi ba jiu shi".to_owned(),
                String::new(),
                mixed_overlong_lead,
                vec![0.0, -2.0, -3.0],
                false,
                40,
            )
            .unwrap();
        assert!(!fallback.used_remote && !fallback.timed_out);

        // Non-lead overlong tail candidate (> 8 chars) is skipped and sets `skipped_overlong_candidate = true`.
        let tail_overlong = vec![
            "八字正常词组甲乙".to_owned(),
            "八字正常词组丙丁".to_owned(),
            "十字异常超长候选项甲".to_owned(),
        ];
        let prep_skipped = session
            .prepare_remote_rank_request_detailed(
                InputFieldClass::Normal,
                1,
                3,
                "ba zi zheng chang ci zu jia yi".to_owned(),
                String::new(),
                tail_overlong.clone(),
                None,
                false,
            )
            .unwrap()
            .expect("8-char lead still sends");
        assert!(prep_skipped.skipped_overlong_candidate);
        assert!(!prep_skipped.sent_base_scores.contains_key(&2));

        // SAFE-001 (`InputFieldClass::Password` / SensitiveBaseOnly): physical network & learning cutoff.
        assert!(
            session
                .prepare_remote_rank_request_detailed(
                    InputFieldClass::Password,
                    1,
                    4,
                    "ni hao".to_owned(),
                    String::new(),
                    vec!["你好".to_owned(), "拟好".to_owned()],
                    None,
                    false,
                )
                .unwrap()
                .is_none()
        );
        let pw_rerank = session
            .request_remote_rerank_stable(
                InputFieldClass::Password,
                1,
                4,
                "ni hao".to_owned(),
                String::new(),
                vec!["你好".to_owned(), "拟好".to_owned()],
                vec![0.0, -1.0],
                false,
                40,
            )
            .unwrap();
        assert!(!pw_rerank.used_remote && !pw_rerank.timed_out);
        assert!(pw_rerank.candidates.iter().all(|c| !c.is_low_confidence));
        assert!(!session.record_composed_term(
            InputFieldClass::Password,
            "敏感密码".to_owned(),
            "min gan mi ma".to_owned(),
        ));
        assert!(!session.record_selection(
            InputFieldClass::Password,
            "mingan".to_owned(),
            "敏感".to_owned(),
            "min gan".to_owned(),
            String::new(),
            None,
        ));
    }

    #[test]
    fn track_b_t9_constrained_decode_user_data_filtering_separator_spans_and_slot_options() {
        let entries = vec![
            SourceEntry { term: "基".into(), pinyin: "ji".into(), weight: 400_000.0 },
            SourceEntry { term: "础".into(), pinyin: "chu".into(), weight: 350_000.0 },
            SourceEntry { term: "此".into(), pinyin: "ci".into(), weight: 500_000.0 },
            SourceEntry { term: "举".into(), pinyin: "ju".into(), weight: 500_000.0 },
            SourceEntry { term: "词".into(), pinyin: "ci".into(), weight: 400_000.0 },
            SourceEntry { term: "库".into(), pinyin: "ku".into(), weight: 300_000.0 },
            SourceEntry { term: "路".into(), pinyin: "lu".into(), weight: 450_000.0 },
            SourceEntry { term: "基础".into(), pinyin: "ji chu".into(), weight: 9_000_000.0 },
            SourceEntry { term: "此举".into(), pinyin: "ci ju".into(), weight: 8_000_000.0 },
            SourceEntry { term: "词库".into(), pinyin: "ci ku".into(), weight: 2_500_000.0 },
            SourceEntry { term: "加".into(), pinyin: "jia".into(), weight: 3_000.0 },
            SourceEntry { term: "坏疽".into(), pinyin: "huai ju".into(), weight: 8_000.0 },
            SourceEntry { term: "坏".into(), pinyin: "huai".into(), weight: 2_000.0 },
            SourceEntry { term: "西".into(), pinyin: "xi".into(), weight: 400_000.0 },
            SourceEntry { term: "安".into(), pinyin: "an".into(), weight: 400_000.0 },
            SourceEntry { term: "哈".into(), pinyin: "ha".into(), weight: 300_000.0 },
            SourceEntry { term: "西安".into(), pinyin: "xi an".into(), weight: 800_000.0 },
        ];
        let lex = Lexicon::from_bytes(encode(&entries).unwrap()).unwrap();
        let session = MobileImeSession::new(RunMode::LocalOnly).expect("session");
        {
            let mut assets = session.assets.lock().unwrap();
            assets.lexicon = lex;
            assets.decoder.reset();
        }

        // SA-185-04: record personal term "基础此举" (`ji chu ci ju`) into user_data.
        assert!(session.record_composed_term(
            InputFieldClass::Normal,
            "基础此举".to_owned(),
            "ji chu ci ju".to_owned(),
        ));
        let unconstrained = session
            .decode_t9(Vec::new(), "542482458".to_owned(), String::new(), 16)
            .expect("unconstrained decode");
        assert_eq!(unconstrained.candidates[0].text, "基础此举");

        // Constraining [7, 9) = "ku" MUST exclude personal term "基础此举" and promote "基础词库" #1!
        let pin_ku = vec![T9SlotConstraint {
            start_digit: 7,
            end_digit: 9,
            syllable: "ku".to_owned(),
        }];
        let constrained = session
            .decode_t9_constrained(
                Vec::new(),
                "542482458".to_owned(),
                pin_ku.clone(),
                String::new(),
                16,
            )
            .expect("constrained decode");
        assert_eq!(constrained.candidates[0].text, "基础词库");
        assert!(
            !constrained.candidates.iter().any(|c| c.text == "基础此举"),
            "personal term violating T9SlotConstraint must not hijack results: {:?}",
            constrained.candidates
        );
        assert_eq!(
            constrained.candidates[0].syllable_spans,
            vec![
                T9SyllableSpan { start_digit: 0, end_digit: 2, syllable: "ji".to_owned() },
                T9SyllableSpan { start_digit: 2, end_digit: 5, syllable: "chu".to_owned() },
                T9SyllableSpan { start_digit: 5, end_digit: 7, syllable: "ci".to_owned() },
                T9SyllableSpan { start_digit: 7, end_digit: 9, syllable: "ku".to_owned() },
            ]
        );

        // SA-185-03: query_t9_slot_options on constrained [7, 9) still shows sibling options (ju/ku/lu)
        // with attested `ku` ordered first.
        let slot3 = session
            .query_t9_slot_options(Vec::new(), "542482458".to_owned(), pin_ku, 7, 9)
            .expect("query slot3");
        assert_eq!(slot3.first().map(|o| o.syllable.as_str()), Some("ku"));
        assert!(slot3.iter().any(|o| o.syllable == "ju" && !o.is_cross_boundary));
        assert!(slot3.iter().any(|o| o.syllable == "lu" && !o.is_cross_boundary));

        // Two-tier query on [0, 2): same-interval `ji` ahead of cross-boundary `jia` [0, 3).
        let slot0 = session
            .query_t9_slot_options(Vec::new(), "542482458".to_owned(), Vec::new(), 0, 2)
            .expect("query slot0");
        let ji_idx = slot0
            .iter()
            .position(|o| o.syllable == "ji" && !o.is_cross_boundary)
            .expect("ji");
        let jia_idx = slot0
            .iter()
            .position(|o| o.syllable == "jia" && o.is_cross_boundary && o.end_digit == 3)
            .expect("jia");
        assert!(ji_idx < jia_idx, "same-span must precede cross-boundary: {slot0:?}");

        // SA-185-02: Separator `'` keeps pure `'2'..'9'` digit spans `[0,2), [2,4), [4,6)`.
        let sep = session
            .decode_t9_constrained(
                Vec::new(),
                "94'2642".to_owned(),
                Vec::new(),
                String::new(),
                16,
            )
            .expect("sep decode");
        let xianha = sep
            .candidates
            .iter()
            .find(|c| c.pinyin == "xi an ha")
            .expect("xi an ha candidate");
        assert_eq!(
            xianha.syllable_spans,
            vec![
                T9SyllableSpan { start_digit: 0, end_digit: 2, syllable: "xi".to_owned() },
                T9SyllableSpan { start_digit: 2, end_digit: 4, syllable: "an".to_owned() },
                T9SyllableSpan { start_digit: 4, end_digit: 6, syllable: "ha".to_owned() },
            ]
        );

        // 26-key decode_local keeps `is_low_confidence == false`, `syllable_spans` empty, and `is_t9 == false`.
        let qwerty = session
            .decode_local("xian".to_owned(), String::new(), 8)
            .expect("decode_local");
        assert!(qwerty.candidates.iter().all(|c| !c.is_low_confidence && c.syllable_spans.is_empty()));
        let meta_guard = session.last_decode_meta.lock().unwrap();
        assert!(
            meta_guard.values().all(|m| !m.is_t9),
            "26-key decode_local must mark all CandidateStructMeta.is_t9 == false"
        );
    }

    #[test]
    fn reading_syllable_spans_disambiguates_mixed_lane_a_c_prefixes_and_jianpin_user_terms() {
        // 1) Mixed Lane-A / Lane-C map on n <= 6: lexicographically earlier Lane-C path
        //    `"ji an chu"` (SingleInitial `j` consuming 1 digit `[0, 1)`) must NOT hijack a
        //    2-digit full-syllable prefix `"ji"` (`expected_pure_digits == 2`) ahead of Lane-A
        //    `"ji chu"` (`digit_ends = [2, 5]`), and zero-penalty non-tail paths win priority.
        let path_digit_ends = BTreeMap::from([
            ("ji an chu".to_owned(), vec![1, 3, 6]),
            ("ji ba".to_owned(), vec![2, 4]),
            ("ji chu".to_owned(), vec![2, 5]),
        ]);
        let path_penalties = BTreeMap::from([
            ("ji an chu".to_owned(), 2.0_f32),
            ("ji ba".to_owned(), 0.0_f32),
            ("ji chu".to_owned(), 0.0_f32),
        ]);
        let path_is_tail = BTreeMap::from([
            ("ji an chu".to_owned(), false),
            ("ji ba".to_owned(), true),
            ("ji chu".to_owned(), false),
        ]);
        let prefix_2_digits = reading_syllable_spans(
            "ji",
            0,
            2,
            &path_digit_ends,
            &path_penalties,
            &path_is_tail,
        );
        assert_eq!(
            prefix_2_digits,
            vec![T9SyllableSpan {
                start_digit: 0,
                end_digit: 2,
                syllable: "ji".to_owned(),
            }]
        );
        // 1-digit initial prefix matches the 1-digit Lane-C span cleanly.
        let prefix_1_digit = reading_syllable_spans(
            "ji",
            0,
            1,
            &path_digit_ends,
            &path_penalties,
            &path_is_tail,
        );
        assert_eq!(
            prefix_1_digit,
            vec![T9SyllableSpan {
                start_digit: 0,
                end_digit: 1,
                syllable: "ji".to_owned(),
            }]
        );

        // 2) Jianpin personal term fallback (`5225` -> `"ji chu ci ku"`, 4 digits, 4 unlocked
        //    syllables, total_letters = 9 != 4) MUST align 1-digit-per-syllable `[0,1)..[3,4)`
        //    instead of clamping to malformed `[0,2), [2,4), [4,4), [4,4)`.
        let empty_ends = BTreeMap::new();
        let empty_pen = BTreeMap::new();
        let empty_tail = BTreeMap::new();
        let jianpin_spans = reading_syllable_spans(
            "ji chu ci ku",
            0,
            4,
            &empty_ends,
            &empty_pen,
            &empty_tail,
        );
        assert_eq!(
            jianpin_spans,
            vec![
                T9SyllableSpan { start_digit: 0, end_digit: 1, syllable: "ji".to_owned() },
                T9SyllableSpan { start_digit: 1, end_digit: 2, syllable: "chu".to_owned() },
                T9SyllableSpan { start_digit: 2, end_digit: 3, syllable: "ci".to_owned() },
                T9SyllableSpan { start_digit: 3, end_digit: 4, syllable: "ku".to_owned() },
            ]
        );

        // 3) End-to-end n <= 6 decode (`54248` -> `ji chu`) with a 2-digit prefix `"基"` (`consumed_bytes == 2`)
        //    and a 4-digit jianpin user term (`5225` -> `"基础词库"` `"ji chu ci ku"`).
        let entries = vec![
            SourceEntry { term: "基".into(), pinyin: "ji".into(), weight: 500_000.0 },
            SourceEntry { term: "础".into(), pinyin: "chu".into(), weight: 400_000.0 },
            SourceEntry { term: "基础".into(), pinyin: "ji chu".into(), weight: 900_000.0 },
            SourceEntry { term: "安".into(), pinyin: "an".into(), weight: 400_000.0 },
            SourceEntry { term: "基安".into(), pinyin: "ji an".into(), weight: 300_000.0 },
        ];
        let lex = Lexicon::from_bytes(encode(&entries).unwrap()).unwrap();
        let session = MobileImeSession::new(RunMode::LocalOnly).expect("session");
        {
            let mut assets = session.assets.lock().unwrap();
            assets.lexicon = lex;
            assets.decoder.reset();
        }
        let n5 = session
            .decode_t9_constrained(
                Vec::new(),
                "54248".to_owned(),
                Vec::new(),
                String::new(),
                16,
            )
            .expect("decode 54248");
        let ji_prefix = n5
            .candidates
            .iter()
            .find(|c| c.text == "基" && c.consumed_bytes == 2)
            .expect("2-digit prefix 基");
        assert_eq!(
            ji_prefix.syllable_spans,
            vec![T9SyllableSpan {
                start_digit: 0,
                end_digit: 2,
                syllable: "ji".to_owned(),
            }]
        );

        assert!(session.record_composed_term(
            InputFieldClass::Normal,
            "基础词库".to_owned(),
            "ji chu ci ku".to_owned(),
        ));
        let jianpin_res = session
            .decode_t9_constrained(
                Vec::new(),
                "5225".to_owned(),
                Vec::new(),
                String::new(),
                16,
            )
            .expect("decode jianpin 5225");
        let user_jp = jianpin_res
            .candidates
            .iter()
            .find(|c| c.text == "基础词库")
            .expect("jianpin personal term 基础词库");
        assert_eq!(
            user_jp.syllable_spans,
            vec![
                T9SyllableSpan { start_digit: 0, end_digit: 1, syllable: "ji".to_owned() },
                T9SyllableSpan { start_digit: 1, end_digit: 2, syllable: "chu".to_owned() },
                T9SyllableSpan { start_digit: 2, end_digit: 3, syllable: "ci".to_owned() },
                T9SyllableSpan { start_digit: 3, end_digit: 4, syllable: "ku".to_owned() },
            ]
        );
    }
}
