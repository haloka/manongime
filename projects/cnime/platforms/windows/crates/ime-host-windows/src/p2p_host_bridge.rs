use std::net::SocketAddr;
use std::ops::Deref;
use std::path::PathBuf;
use std::sync::Arc;

use ime_lua::set_local_utc_offset_minutes;
use ime_p2p_quic::{
    HubError, PlatformKind, RelayError, TransportError, WS_CLOSE_DAILY_QUOTA_EXCEEDED,
    WS_CLOSE_MONTHLY_FUSE_TRIPPED, WS_CLOSE_PROTOCOL_MISMATCH,
};
pub use ime_p2p_quic::{
    CNIME_NET_PROTOCOL_VERSION, PairingQrVersionCheck, inspect_pairing_qr_version,
    local_net_protocol_version,
};
use windows::Win32::System::Power::{GetSystemPowerStatus, SYSTEM_POWER_STATUS};
use windows::Win32::System::Time::{GetTimeZoneInformation, TIME_ZONE_INFORMATION};

pub use ime_desktop_engine::HostLuaExtension;
#[allow(unused_imports)]
pub(crate) use ime_desktop_engine::{HOST_COMPUTE_TELEMETRY, spawn_primary_neural_benchmark};
pub use ime_p2p_host::{
    ClipboardPlatformAdapter, ClipboardSyncState, CrdtSyncHandler, CrdtSyncV3Request,
    CrdtSyncV3Response, CredentialsStore, DEFAULT_P2P_PORT, HostSystemProbe, HubAccountStatusView,
    HubDirectoryRefreshResult, HubLinkPollView, LuaApplyHandler, NodeIdChangeHandler,
    P2pDiagLevel, P2pDiagLogger, P2pHostBridge, P2pPlatformEnv, PairedPhoneItem, PairingPollView,
    PairingTicketView, PendingLuaView, SYNC_USERDATA_ACK_CHUNK_V3, SYNC_USERDATA_ACK_DONE_V3,
    SYNC_USERDATA_CHUNK_V3, SYNC_USERDATA_DONE_V3, SYNC_USERDATA_NEED_FULL_V3, encode_hex,
    execute_crdt_sync_v3_on_userdata,
};

use crate::clipboard_watcher::{SensitiveRefreshHook, Win32ClipboardAdapter};
use crate::p2p_credentials_store::DpapiCredentialsStore;

const TIME_ZONE_ID_STANDARD: u32 = 1;
const TIME_ZONE_ID_DAYLIGHT: u32 = 2;

/// Queries Win32 `GetSystemPowerStatus` for real AC vs battery power state.
pub(crate) fn query_windows_on_ac_power() -> bool {
    let mut status = SYSTEM_POWER_STATUS::default();
    // SAFETY: `status` is a valid mutable `SYSTEM_POWER_STATUS` struct.
    if unsafe { GetSystemPowerStatus(&mut status) }.is_ok() {
        status.ACLineStatus != 0
    } else {
        true
    }
}

fn query_windows_utc_offset_minutes() -> i32 {
    let mut tzi = TIME_ZONE_INFORMATION::default();
    // SAFETY: `tzi` is a valid mutable `TIME_ZONE_INFORMATION` struct.
    let rc = unsafe { GetTimeZoneInformation(&mut tzi) };
    let extra_bias = if rc == TIME_ZONE_ID_DAYLIGHT {
        tzi.DaylightBias
    } else if rc == TIME_ZONE_ID_STANDARD {
        tzi.StandardBias
    } else {
        0
    };
    -tzi.Bias.saturating_add(extra_bias)
}

/// Initializes `ime-lua` process-wide local UTC offset from Windows timezone configuration.
pub fn init_windows_local_timezone_offset() {
    set_local_utc_offset_minutes(query_windows_utc_offset_minutes());
}

pub(crate) struct Win32SystemProbe;

impl HostSystemProbe for Win32SystemProbe {
    fn is_on_ac_power(&self) -> bool {
        query_windows_on_ac_power()
    }

    fn local_utc_offset_minutes(&self) -> i32 {
        query_windows_utc_offset_minutes()
    }

    fn platform_kind(&self) -> PlatformKind {
        PlatformKind::Windows
    }
}

pub(crate) struct WinHostP2pDiagLogger;

impl P2pDiagLogger for WinHostP2pDiagLogger {
    fn is_enabled(&self) -> bool {
        crate::diag_log::is_enabled()
    }

    fn log_event(&self, level: P2pDiagLevel, event: &'static str, detail: &str) {
        let mapped = match level {
            P2pDiagLevel::Info => crate::diag_log::Level::Info,
            P2pDiagLevel::Warn => crate::diag_log::Level::Warn,
            P2pDiagLevel::Error => crate::diag_log::Level::Error,
        };
        crate::diag_log::log(mapped, "p2p", event, detail);
    }
}

pub(crate) fn windows_p2p_env() -> P2pPlatformEnv {
    windows_p2p_env_with_sensitive_refresh(None)
}

pub(crate) fn windows_p2p_env_with_sensitive_refresh(
    refresh_sensitive: Option<SensitiveRefreshHook>,
) -> P2pPlatformEnv {
    P2pPlatformEnv {
        probe: Arc::new(Win32SystemProbe),
        credentials: Arc::new(DpapiCredentialsStore),
        clipboard: Arc::new(Win32ClipboardAdapter::with_sensitive_refresh(
            refresh_sensitive,
        )),
    }
}

/// Windows wrapper preserving `P2pSwitch::new(dir, bind_addr)` & hook constructors over
/// `ime_p2p_host::P2pSwitch`.
pub struct P2pSwitch(ime_p2p_host::P2pSwitch);

impl P2pSwitch {
    #[must_use]
    pub fn new(directory: PathBuf, bind_addr: SocketAddr) -> Self {
        Self(
            ime_p2p_host::P2pSwitch::new(directory, bind_addr, windows_p2p_env())
                .with_diag_logger(Arc::new(WinHostP2pDiagLogger)),
        )
    }

    #[must_use]
    pub fn new_with_hooks(
        directory: PathBuf,
        bind_addr: SocketAddr,
        crdt_sync: Option<CrdtSyncHandler>,
        lua_apply: Option<LuaApplyHandler>,
    ) -> Self {
        Self::new_with_all_hooks(directory, bind_addr, crdt_sync, lua_apply, None)
    }

    #[must_use]
    pub fn new_with_all_hooks(
        directory: PathBuf,
        bind_addr: SocketAddr,
        crdt_sync: Option<CrdtSyncHandler>,
        lua_apply: Option<LuaApplyHandler>,
        on_node_id: Option<NodeIdChangeHandler>,
    ) -> Self {
        Self::new_with_all_hooks_and_sensitive_refresh(
            directory,
            bind_addr,
            crdt_sync,
            lua_apply,
            on_node_id,
            None,
        )
    }

    #[must_use]
    pub(crate) fn new_with_all_hooks_and_sensitive_refresh(
        directory: PathBuf,
        bind_addr: SocketAddr,
        crdt_sync: Option<CrdtSyncHandler>,
        lua_apply: Option<LuaApplyHandler>,
        on_node_id: Option<NodeIdChangeHandler>,
        refresh_sensitive: Option<SensitiveRefreshHook>,
    ) -> Self {
        Self(
            ime_p2p_host::P2pSwitch::new_with_all_hooks(
                directory,
                bind_addr,
                windows_p2p_env_with_sensitive_refresh(refresh_sensitive),
                crdt_sync,
                lua_apply,
                on_node_id,
            )
            .with_diag_logger(Arc::new(WinHostP2pDiagLogger)),
        )
    }

    pub fn clone_control_handle(&self) -> Self {
        Self(self.0.clone_control_handle())
    }

    pub fn set_sensitive_input_active(&self, active: bool) {
        self.0.set_sensitive_input_active(active);
    }

    pub fn tombstone_local_sensitive_clipboard_text(&self, text: &str) {
        self.0.tombstone_local_sensitive_clipboard_text(text);
    }
}

impl Deref for P2pSwitch {
    type Target = ime_p2p_host::P2pSwitch;

    fn deref(&self) -> &Self::Target {
        &self.0
    }
}

/// Returns a clear Chinese pre-pairing error message when a QR / pasted URI is not compatible
/// with local `v2`, explicitly naming which side must upgrade. Returns `None` for `CompatibleV2`.
#[must_use]
pub fn format_pairing_qr_version_error(check: &PairingQrVersionCheck) -> Option<String> {
    match check {
        PairingQrVersionCheck::CompatibleV2 => None,
        PairingQrVersionCheck::RemoteTooOld {
            local_pv,
            remote_pv,
        } => Some(match remote_pv {
            Some(r) => format!(
                "对端配对协议版本过旧（对端 v{r}，本机 v{local_pv}），请先升级对端（手机/另一台设备）的码农输入法至最新版本后再重新生成二维码配对。"
            ),
            None => format!(
                "对端配对协议版本过旧（本机 v{local_pv}），请先升级对端码农输入法至最新版本后再重新配对。"
            ),
        }),
        PairingQrVersionCheck::LocalTooOld {
            local_pv,
            remote_pv,
        } => Some(format!(
            "本机协议版本过旧（本机 v{local_pv}，对端 v{remote_pv}），请先将本机 Windows 码农输入法升级至最新版本后再进行配对。"
        )),
        PairingQrVersionCheck::Malformed { .. } => Some(format!(
            "配对链接格式无效或已损坏，请确认输入完整的 cnime://pair?v=3&pv={}&... 配对链接。",
            local_net_protocol_version()
        )),
    }
}

/// Returns `true` when the Hub error requires halting automatic tight reconnect loops
/// (protocol version mismatch `426`, daily quota `429`, or monthly fuse/table full `503`).
#[must_use]
pub fn should_stop_reconnect_for_hub_error(err: &HubError) -> bool {
    err.is_protocol_version_mismatch()
        || err.is_daily_quota_exceeded()
        || err.is_monthly_fuse_or_table_full()
}

/// Returns `true` when the Relay/Signal error requires halting automatic tight reconnect loops
/// (`426 protocol_version_mismatch` / WS `4004` or quota/fuse `429`/`503`/`4008`/`4009`).
#[must_use]
pub fn should_stop_reconnect_for_relay_error(err: &RelayError) -> bool {
    err.is_protocol_version_mismatch() || err.is_quota_or_fuse_rejected()
}

/// Formats a `HubError` into a redacted, actionable Chinese status message.
#[must_use]
pub fn format_hub_error_zh(err: &HubError) -> String {
    let local_pv = local_net_protocol_version();
    if err.is_protocol_version_mismatch() {
        return format!(
            "云端 imehub 协议版本不兼容（HTTP 426 protocol_version_mismatch，本机 v{local_pv}）：请升级本机码农输入法或等待云端升级完成，已停止自动重连。"
        );
    }
    if err.is_daily_quota_exceeded() {
        let retry = err
            .retry_after_secs()
            .map(|s| format!("，请约 {s} 秒后再试"))
            .unwrap_or_default();
        return format!(
            "当日中继流量配额已达上限（HTTP 429 daily_quota_exceeded{retry}），已暂停中继重试；局域网/IPv6/STUN 直连不受影响。"
        );
    }
    if err.is_monthly_fuse_or_table_full() {
        let retry = err
            .retry_after_secs()
            .map(|s| format!("，请约 {s} 秒后再试"))
            .unwrap_or_default();
        return format!(
            "中继节点已触发月度流量熔断或容量上限（HTTP 503{retry}），已暂停中继重试；局域网/IPv6/STUN 直连不受影响。"
        );
    }
    match err {
        HubError::Status { status: 426, .. } => {
            "网络代理拦截了协议升级请求（HTTP 426），请检查系统代理或企业防火墙设置。".to_owned()
        }
        HubError::Status { status, .. } => {
            format!("imehub 服务返回异常状态（HTTP {status}），请稍后重试。")
        }
        HubError::InvalidUrl(_) => "imehub 服务地址无效。".to_owned(),
        HubError::Http(_) => "无法连接到 imehub 服务，请检查网络连接。".to_owned(),
        HubError::Decode(_) | HubError::Envelope(_) => {
            "imehub 响应校验失败，请确认本机与服务端均为协议 v2 最新版本。".to_owned()
        }
        HubError::Crypto(_) => "本地加密凭据校验失败，请检查凭据或重新绑定账号。".to_owned(),
    }
}

/// Formats a `RelayError` into a redacted, actionable Chinese status message.
#[must_use]
pub fn format_relay_error_zh(err: &RelayError) -> String {
    let local_pv = local_net_protocol_version();
    if err.is_protocol_version_mismatch() {
        return format!(
            "协同节点协议版本不兼容（本机 v{local_pv}，HTTP 426 / WS {WS_CLOSE_PROTOCOL_MISMATCH}）：已停止该节点重连死循环并进入冷却，请升级本机码农输入法或等待节点升级。"
        );
    }
    match err {
        RelayError::HttpStatus {
            status: 429,
            retry_after_secs,
            ..
        } => {
            let retry = retry_after_secs
                .map(|s| format!("，请约 {s} 秒后再试"))
                .unwrap_or_default();
            format!(
                "当日中继流量配额已用尽（HTTP 429{retry}），已暂停中继重连；局域网与直连通道不受影响。"
            )
        }
        RelayError::Closed {
            code: Some(WS_CLOSE_DAILY_QUOTA_EXCEEDED),
            ..
        } => format!(
            "当日中继流量配额已用尽（WS {WS_CLOSE_DAILY_QUOTA_EXCEEDED}），已暂停中继重连；局域网与直连通道不受影响。"
        ),
        RelayError::HttpStatus {
            status: 503,
            code,
            retry_after_secs,
        } if matches!(code.as_str(), "monthly_fuse_tripped" | "quota_table_full") => {
            let retry = retry_after_secs
                .map(|s| format!("，请约 {s} 秒后再试"))
                .unwrap_or_default();
            format!(
                "中继节点已触发月度流量熔断或容量保护（HTTP 503 {code}{retry}），已暂停中继重连；局域网与直连通道不受影响。"
            )
        }
        RelayError::Closed {
            code: Some(WS_CLOSE_MONTHLY_FUSE_TRIPPED),
            ..
        } => format!(
            "中继节点已触发月度流量熔断（WS {WS_CLOSE_MONTHLY_FUSE_TRIPPED}），已暂停中继重连；局域网与直连通道不受影响。"
        ),
        RelayError::HttpStatus { status: 426, .. } => {
            "网络代理拦截了 WebSocket 升级请求（HTTP 426 upgrade_required），正在尝试切换其他通道或请检查代理设置。".to_owned()
        }
        RelayError::HttpStatus { status, .. } => {
            format!("中继节点返回异常状态（HTTP {status}），稍后将按退避策略重试。")
        }
        RelayError::Tls(_) => "中继节点 TLS 证书校验失败，请检查系统时间或网络环境。".to_owned(),
        RelayError::Proxy(_) => "无法通过系统代理连接中继节点，请检查代理配置。".to_owned(),
        RelayError::ReadyTimeout | RelayError::PongTimeout => {
            "中继节点响应超时，请检查网络连接。".to_owned()
        }
        RelayError::Io(_)
        | RelayError::Handshake(_)
        | RelayError::Protocol(_)
        | RelayError::InvalidUrl(_)
        | RelayError::FrameTooLarge { .. }
        | RelayError::Closed { .. } => "中继连接已断开，可优先使用局域网或直连协同。".to_owned(),
    }
}

/// Formats a `TransportError` into a redacted Chinese status message without guessing remote
/// protocol versions on ALPN `0x0178` (`remote == None`).
#[must_use]
pub fn format_transport_error_zh(err: &TransportError) -> String {
    match err {
        TransportError::ProtocolVersionMismatch {
            local,
            remote: Some(r),
        } if *r < *local => format!(
            "对端协同协议版本过旧（对端 v{r}，本机 v{local}）：请先升级对端（手机/另一台设备）码农输入法至最新版本。"
        ),
        TransportError::ProtocolVersionMismatch {
            local,
            remote: Some(r),
        } => format!(
            "本机协同协议版本过旧（本机 v{local}，对端 v{r}）：请先升级本机 Windows 码农输入法至最新版本。"
        ),
        TransportError::ProtocolVersionMismatch {
            local,
            remote: None,
        } => format!(
            "协同协议版本不兼容（本机 v{local}，QUIC ALPN 协商失败）：请确认电脑与手机端均已升级到最新版码农输入法（协议 v{local}）。"
        ),
        _ => "点对点加密传输连接失败，请检查局域网或跨网连接状态。".to_owned(),
    }
}

#[cfg(test)]
use {
    crate::p2p_credentials_store::load_credentials,
    base64::{Engine as _, engine::general_purpose::STANDARD as BASE64_STD},
    ime_ipc_protocol::{
        DecodeCandidatePayload, DecodeResponsePayload, DecodeStatus, Frame, MessageKind,
        RankRequestPayload, RankResponsePayload,
    },
    ime_p2p_host::{
        LuaProposeReq, MAX_SYNC_ENVELOPE_BYTES, UserDataSyncAckChunkV3, UserDataSyncAckDoneV3,
        UserDataSyncChunkV3, UserDataSyncDoneV3, score_rank_request,
    },
    ime_p2p_quic::{
        CLIPBOARD_ACK_KIND, CLIPBOARD_DISABLED_KIND, CLIPBOARD_EMPTY_KIND, CLIPBOARD_LATEST_KIND,
        CLIPBOARD_SYNC_KIND, CNIME_PROTOCOL_MISMATCH_CODE, ClipboardSyncItemV1,
        ClipboardSyncLatestReqV1, MAX_CLIPBOARD_ENVELOPE_BYTES, MAX_PAIRING_ENVELOPE_BYTES,
        MAX_PROBE_ENVELOPE_BYTES, MlDsa87Identity, PAIR_ACK_KIND, PAIR_REQUEST_KIND, PairAckV3,
        PairRequestV3, QrPairingTicket, SyncEnvelope, TrustPolicy, decode_proof_b64,
        derive_sas_code, encode_proof_b64, export_pairing_ekm, format_sas_grouped,
        read_envelope_frame, recv_cnip_datagram, send_cnip_datagram, write_envelope_frame,
        write_envelope_frame_with_limit,
    },
    std::fs,
    std::sync::Mutex,
    std::thread,
    std::time::{Duration, Instant},
};
#[cfg(test)]
mod tests {
    use super::*;
    use std::net::Ipv4Addr;

    use ime_ipc_protocol::{DecodeResolutionKind, RankCandidatePayload};
    use ime_p2p_quic::{
        P2pClient, compute_pair_request_proof, verify_pair_ack_proof,
    };

    fn is_valid_host_rank_model_identity(model_id: &str, model_version: &str) -> bool {
        match model_id {
            "cnime-host-base" | "cnime-host-lm" | "cnime-host-neural" => model_version == "1",
            "cnime-host-neural-v2" => model_version == "2-w1.85",
            _ => false,
        }
    }

    fn assert_valid_host_rank_model_identity(resp: &RankResponsePayload) {
        assert!(
            is_valid_host_rank_model_identity(&resp.model_id, &resp.model_version),
            "unexpected host rank model identity: model_id={}, model_version={}",
            resp.model_id,
            resp.model_version
        );
    }

    #[test]
    fn host_lua_extension_injects_and_preserves_decode_candidates() {
        let ext = HostLuaExtension::from_script(ime_lua::DEFAULT_LUA_RULES).expect("lua ext");
        let mut resp = DecodeResponsePayload {
            rerank_preview: None,
            context_rank_ticket: 0,
            status: ime_ipc_protocol::DecodeStatus::Ready,
            resolution: DecodeResolutionKind::Exact,
            correction: ime_ipc_protocol::DecodeCorrectionKind::None,
            correction_start: 0,
            correction_end: 0,
            corrected_syllable: String::new(),
            context_epoch: 1,
            elapsed_us: 100,
            engine_generation_id: [0; 32],
            lexicon_schema: ime_ipc_protocol::LEXICON_SCHEMA_VERSION,
            decoder_schema: ime_ipc_protocol::DECODER_SCHEMA_VERSION,
            consumed_input_bytes: 2,
            candidates: vec![DecodeCandidatePayload {
                stable_id: 99,
                text: "日期".to_owned(),
                score: -1.0,
                base_rank: 0,
                consumed_input_bytes: 2,
            }],
            candidate_subtitles: Vec::new(),
        };
        ext.apply_to_decode_response("rq", "", &mut resp);
        assert!(resp.candidates.len() >= 2);
        // First item is Lua-injected ISO date, second preserves existing stable_id=99.
        assert_eq!(resp.candidates[0].text.len(), 10);
        assert_eq!(resp.candidates[1].text, "日期");
        assert_eq!(resp.candidates[1].stable_id, 99);
        assert!(resp.encode().is_ok(), "Lua-modified Ready response must pass IPC validation");

        // Built-in Lua rule `uuid` on NoCandidates response must upgrade to Ready/Exact and encode cleanly!
        let mut empty_resp = DecodeResponsePayload {
            rerank_preview: None,
            context_rank_ticket: 0,
            status: DecodeStatus::NoCandidates,
            resolution: DecodeResolutionKind::None,
            correction: ime_ipc_protocol::DecodeCorrectionKind::None,
            correction_start: 0,
            correction_end: 0,
            corrected_syllable: String::new(),
            context_epoch: 1,
            elapsed_us: 50,
            engine_generation_id: [0; 32],
            lexicon_schema: ime_ipc_protocol::LEXICON_SCHEMA_VERSION,
            decoder_schema: ime_ipc_protocol::DECODER_SCHEMA_VERSION,
            consumed_input_bytes: 0,
            candidates: Vec::new(),
            candidate_subtitles: Vec::new(),
        };
        ext.apply_to_decode_response("uuid", "", &mut empty_resp);
        assert_eq!(empty_resp.status, DecodeStatus::Ready);
        assert_eq!(empty_resp.resolution, DecodeResolutionKind::Exact);
        assert_eq!(empty_resp.consumed_input_bytes, 4);
        assert_eq!(empty_resp.candidates.len(), 1);
        assert!(empty_resp.encode().is_ok(), "Lua-upgraded NoCandidates response must pass IPC validation");
    }

    #[test]
    fn phone_collaboration_switch_opens_nothing_until_turned_on_and_frees_the_port_when_off() {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_nanos());
        let dir =
            std::env::temp_dir().join(format!("cnime-p2p-switch-{}-{nanos}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let credentials = dir.join("p2p-credentials.dpapi");
        let switch = P2pSwitch::new(dir.clone(), SocketAddr::from((Ipv4Addr::LOCALHOST, 0)));

        // Off (the default): no listener, and no device credentials are created.
        switch.apply(false);
        assert!(switch.listen_addr().is_none());
        assert!(!credentials.exists());
        assert!(switch.status_line().contains("已关闭"));

        switch.apply(true);
        let addr = switch.listen_addr().expect("listening once switched on");
        assert!(credentials.exists());
        assert!(switch.status_line().contains(&addr.to_string()));
        // Applying the same state again keeps the same listener.
        switch.apply(true);
        assert_eq!(switch.listen_addr(), Some(addr));

        switch.apply(false);
        assert!(switch.listen_addr().is_none());
        assert!(switch.status_line().contains("已关闭"));
        // The UDP port is really released.
        std::net::UdpSocket::bind(addr).expect("port freed after switching off");

        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn p2p_host_bridge_answers_rank_request_over_pqc_quic() {
        let host_id = MlDsa87Identity::generate().expect("host id");
        let mobile_id = MlDsa87Identity::generate().expect("mobile id");
        let host_pk = host_id.public_key_array();
        let mobile_pk = mobile_id.public_key_array();

        let mut bridge = P2pHostBridge::start_with_identity(
            SocketAddr::from((Ipv4Addr::LOCALHOST, 0)),
            host_id,
            TrustPolicy::PinnedPubkeys(vec![mobile_pk]),
        )
        .expect("start bridge");
        let addr = bridge.listen_addr();
        assert!(bridge.pairing_uri().starts_with("cnime://pair?v=3&pv=2&"));

        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("rt");
        rt.block_on(async move {
            let client = P2pClient::new(
                SocketAddr::from((Ipv4Addr::LOCALHOST, 0)),
                &mobile_id,
                TrustPolicy::PinnedPubkeys(vec![host_pk]),
            )
            .expect("client");
            let conn = client.connect(addr).await.expect("connect bridge");

            let (_, pong) = ime_p2p_quic::probe_peer_rtt(&conn, Duration::from_secs(2))
                .await
                .expect("probe peer rtt");
            assert_eq!(
                pong.max_rank_candidate_chars,
                Some(ime_ipc_protocol::MAX_RANK_CANDIDATE_CHARS as u8),
                "Windows host must advertise 12-char rank limit in ProbePongV1"
            );

            let req = RankRequestPayload {
                context_epoch: 7,
                pool_revision: 11,
                deadline_ms: 45,
                syllable_count: 2,
                normalized_pinyin: "ma nong".to_owned(),
                left_context: "当".to_owned(),
                candidates: vec![
                    RankCandidatePayload {
                        stable_id: 1,
                        text: "码农".to_owned(),
                        base_score: -1.0,
                        base_rank: 0,
                        consumed_input_bytes: 6,
                    },
                    RankCandidatePayload {
                        stable_id: 2,
                        text: "马农".to_owned(),
                        base_score: -5.0,
                        base_rank: 1,
                        consumed_input_bytes: 6,
                    },
                ],
            };
            let frame = Frame::new_p2p_v2(
                MessageKind::RankRequest,
                req.encode().expect("encode req"),
                1,
                11,
                7,
                11,
            )
            .expect("frame");
            send_cnip_datagram(&conn, &frame).expect("send");

            let reply = recv_cnip_datagram(&conn).await.expect("recv");
            assert_eq!(reply.header.kind, MessageKind::RankResponse);
            let resp = RankResponsePayload::decode(&reply.payload).expect("decode resp");
            assert_eq!(resp.context_epoch, 7);
            assert_eq!(resp.pool_revision, 11);
            assert_valid_host_rank_model_identity(&resp);
            assert_eq!(resp.scores.len(), 2);
            conn.close(0u32.into(), b"done");
            tokio::time::sleep(std::time::Duration::from_millis(2)).await;
            client.close();
        });
        bridge.stop();
    }

    #[test]
    fn p2p_host_bridge_reranks_9_to_12_char_candidates_and_validates_model_identity() {
        assert!(is_valid_host_rank_model_identity("cnime-host-base", "1"));
        assert!(is_valid_host_rank_model_identity("cnime-host-lm", "1"));
        assert!(is_valid_host_rank_model_identity("cnime-host-neural", "1"));
        assert!(is_valid_host_rank_model_identity(
            "cnime-host-neural-v2",
            "2-w1.85"
        ));
        assert!(!is_valid_host_rank_model_identity(
            "cnime-host-neural-v2",
            "1"
        ));
        assert!(!is_valid_host_rank_model_identity(
            "cnime-host-neural",
            "2-w1.85"
        ));
        assert!(!is_valid_host_rank_model_identity("cnime-host-unknown", "1"));

        let host_id = MlDsa87Identity::generate().expect("host id");
        let mobile_id = MlDsa87Identity::generate().expect("mobile id");
        let host_pk = host_id.public_key_array();
        let mobile_pk = mobile_id.public_key_array();

        let mut bridge = P2pHostBridge::start_with_identity(
            SocketAddr::from((Ipv4Addr::LOCALHOST, 0)),
            host_id,
            TrustPolicy::PinnedPubkeys(vec![mobile_pk]),
        )
        .expect("start bridge");
        let addr = bridge.listen_addr();

        let normalized_pinyin = "wo men yi qi lai ce shi jiu dao shi er zi".to_owned();
        let full_consumed = normalized_pinyin
            .bytes()
            .filter(u8::is_ascii_lowercase)
            .count() as u16;
        let nine_char_consumed = "wo men yi qi lai ce shi jiu zi"
            .bytes()
            .filter(u8::is_ascii_lowercase)
            .count() as u16;

        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("rt");
        rt.block_on(async move {
            let client = P2pClient::new(
                SocketAddr::from((Ipv4Addr::LOCALHOST, 0)),
                &mobile_id,
                TrustPolicy::PinnedPubkeys(vec![host_pk]),
            )
            .expect("client");
            let conn = client.connect(addr).await.expect("connect bridge");

            let (_, pong) = ime_p2p_quic::probe_peer_rtt(&conn, Duration::from_secs(2))
                .await
                .expect("probe peer rtt");
            assert_eq!(
                pong.max_rank_candidate_chars,
                Some(ime_ipc_protocol::MAX_RANK_CANDIDATE_CHARS as u8),
                "Windows host must advertise 12-char rank limit in ProbePongV1"
            );

            let req = RankRequestPayload {
                context_epoch: 19,
                pool_revision: 23,
                deadline_ms: 45,
                syllable_count: 12,
                normalized_pinyin: normalized_pinyin.clone(),
                left_context: "今天".to_owned(),
                candidates: vec![
                    RankCandidatePayload {
                        stable_id: 1,
                        text: "我们一起来测试九到十二字".to_owned(), // 12 chars
                        base_score: -3.5,
                        base_rank: 0,
                        consumed_input_bytes: full_consumed,
                    },
                    RankCandidatePayload {
                        stable_id: 2,
                        text: "我们一起来测试九到十儿字".to_owned(), // 12 chars
                        base_score: -4.5,
                        base_rank: 1,
                        consumed_input_bytes: full_consumed,
                    },
                    RankCandidatePayload {
                        stable_id: 3,
                        text: "我们一起来测试九字".to_owned(), // 9 chars (prefix)
                        base_score: -0.5,
                        base_rank: 2,
                        consumed_input_bytes: nine_char_consumed,
                    },
                ],
            };
            assert_eq!(req.candidates[0].text.chars().count(), 12);
            assert_eq!(req.candidates[2].text.chars().count(), 9);

            let frame = Frame::new_p2p_v2(
                MessageKind::RankRequest,
                req.encode().expect("encode 9..=12 char req"),
                1,
                23,
                19,
                23,
            )
            .expect("frame");
            send_cnip_datagram(&conn, &frame).expect("send");

            let reply = recv_cnip_datagram(&conn).await.expect("recv");
            assert_eq!(reply.header.kind, MessageKind::RankResponse);
            let resp = RankResponsePayload::decode(&reply.payload).expect("decode resp");
            assert_eq!(resp.context_epoch, 19);
            assert_eq!(resp.pool_revision, 23);
            assert_valid_host_rank_model_identity(&resp);
            assert_eq!(resp.scores.len(), 3);
            assert_eq!(resp.scores[0].stable_id, 1);
            assert_eq!(resp.scores[1].stable_id, 2);
            assert_eq!(resp.scores[2].stable_id, 3);
            assert!(resp.scores.iter().all(|s| s.score.is_finite()));
            // Shorter 9-char prefix must remain ranked below full-span 12-char candidates.
            assert!(
                resp.scores[0].score > resp.scores[2].score
                    && resp.scores[1].score > resp.scores[2].score,
                "9-char prefix outranked 12-char full-span candidates: {:?}",
                resp.scores
            );

            conn.close(0u32.into(), b"done");
            tokio::time::sleep(std::time::Duration::from_millis(2)).await;
            client.close();
        });
        bridge.stop();
    }

    #[test]
    fn wildcard_bind_emits_non_unspecified_pairing_uri_and_switch_reload_works() {
        let host_id = MlDsa87Identity::generate().expect("host id");
        let bridge = P2pHostBridge::start_with_identity(
            SocketAddr::from((Ipv4Addr::UNSPECIFIED, 0)),
            host_id,
            TrustPolicy::PinnedPubkeys(vec![]),
        )
        .expect("start wildcard bridge");
        let ticket = QrPairingTicket::from_uri(bridge.pairing_uri()).expect("parse pairing uri");
        assert!(!ticket.addr.ip().is_unspecified(), "pairing uri used wildcard ip: {}", ticket.addr);
        assert_eq!(ticket.addr.port(), bridge.listen_addr().port());
        drop(bridge);

        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_nanos());
        let dir =
            std::env::temp_dir().join(format!("cnime-p2p-reload-{}-{nanos}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let switch = P2pSwitch::new(dir.clone(), SocketAddr::from((Ipv4Addr::LOCALHOST, 0)));
        switch.reload_if_running();
        assert!(switch.listen_addr().is_none());

        switch.apply(true);
        let first_addr = switch.listen_addr().expect("first addr");
        switch.reload_if_running();
        assert!(switch.listen_addr().is_some());
        switch.stop();
        let _ = first_addr;
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn p2p_switch_full_pairing_sas_confirm_rerank_and_unpair_flow() {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_nanos());
        let dir =
            std::env::temp_dir().join(format!("cnime-p2p-sas-flow-{}-{nanos}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let switch = Arc::new(P2pSwitch::new(
            dir.clone(),
            SocketAddr::from((Ipv4Addr::LOCALHOST, 0)),
        ));
        switch.apply(true);

        let ticket_view = switch
            .begin_pairing_window(Duration::from_secs(120))
            .expect("begin pairing");
        let ticket = QrPairingTicket::from_uri(&ticket_view.uri).expect("parse ticket");

        let mobile_id = MlDsa87Identity::generate().expect("mobile id");
        let mobile_fp48 = mobile_id.fingerprint_sha384();
        let learned_pc_pk = Arc::new(Mutex::new(None));

        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("rt");
        let switch_bg = Arc::clone(&switch);
        rt.block_on(async move {
            let client = P2pClient::new(
                SocketAddr::from((Ipv4Addr::LOCALHOST, 0)),
                &mobile_id,
                TrustPolicy::PairingFingerprint {
                    expected_sha384: ticket.fingerprint_sha384,
                    learned_pubkey: Arc::clone(&learned_pc_pk),
                },
            )
            .expect("client");
            let conn = client.connect(ticket.addr).await.expect("connect");
            let ekm = export_pairing_ekm(&conn, &ticket.nonce).expect("ekm");
            let mobile_sas = format_sas_grouped(&derive_sas_code(
                &ekm,
                &ticket.fingerprint_sha384,
                &mobile_fp48,
            ));
            let proof = compute_pair_request_proof(
                &ticket.nonce,
                &ekm,
                &mobile_fp48,
                &ticket.fingerprint_sha384,
            );
            let req = PairRequestV3 {
                protocol_version: CNIME_NET_PROTOCOL_VERSION,
                device_id_hex: "de".repeat(16),
                device_name: "SH-51C\x07".to_owned(),
                platform: PlatformKind::Android,
                proof_b64: encode_proof_b64(&proof),
            };
            let (mut send, mut recv) = conn.open_bi().await.expect("open_bi");
            write_envelope_frame(
                &mut send,
                &SyncEnvelope {
                    kind: PAIR_REQUEST_KIND.to_owned(),
                    revision: 3,
                    body: serde_json::to_string(&req).unwrap(),
                },
            )
            .await
            .expect("write req");
            send.finish().expect("finish send");

            // Wait for switch to enter ConfirmSas and check matching SAS before confirming.
            let mut confirmed = false;
            for _ in 0..40 {
                if let PairingPollView::ConfirmSas {
                    request_id,
                    device_name,
                    sas_code,
                    ..
                } = switch_bg.poll_pairing_state()
                {
                    assert_eq!(device_name, "SH-51C");
                    assert_eq!(sas_code, mobile_sas);
                    switch_bg.respond_pairing(request_id, true).expect("confirm");
                    confirmed = true;
                    break;
                }
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
            assert!(confirmed, "pairing never reached ConfirmSas");

            let ack_env = read_envelope_frame(&mut recv, MAX_PAIRING_ENVELOPE_BYTES)
                .await
                .expect("read ack");
            assert_eq!(ack_env.kind, PAIR_ACK_KIND);
            let ack: PairAckV3 = serde_json::from_str(&ack_env.body).expect("parse ack");
            assert_eq!(ack.protocol_version, CNIME_NET_PROTOCOL_VERSION);
            assert!(ack.accepted);
            let ack_proof = decode_proof_b64(&ack.ack_proof_b64).expect("ack proof");
            verify_pair_ack_proof(
                &ticket.nonce,
                &ekm,
                &ticket.fingerprint_sha384,
                &mobile_fp48,
                &ack_proof,
            )
            .expect("valid ack proof");

            // Upgraded connection immediately answers RankRequest Datagrams.
            let rank_req = RankRequestPayload {
                context_epoch: 1,
                pool_revision: 1,
                deadline_ms: 45,
                syllable_count: 2,
                normalized_pinyin: "ma nong".to_owned(),
                left_context: String::new(),
                candidates: vec![
                    RankCandidatePayload {
                        stable_id: 1,
                        text: "码农".to_owned(),
                        base_score: -1.0,
                        base_rank: 0,
                        consumed_input_bytes: 6,
                    },
                    RankCandidatePayload {
                        stable_id: 2,
                        text: "马农".to_owned(),
                        base_score: -5.0,
                        base_rank: 1,
                        consumed_input_bytes: 6,
                    },
                ],
            };
            let frame = Frame::new_p2p_v2(
                MessageKind::RankRequest,
                rank_req.encode().unwrap(),
                1,
                1,
                1,
                1,
            )
            .unwrap();
            send_cnip_datagram(&conn, &frame).unwrap();
            let reply = recv_cnip_datagram(&conn).await.unwrap();
            assert_eq!(reply.header.kind, MessageKind::RankResponse);

            conn.close(0u32.into(), b"done");
            tokio::time::sleep(Duration::from_millis(5)).await;
            client.close();
        });

        let phones = switch.list_paired_phones().expect("list phones");
        assert_eq!(phones.len(), 1);
        assert_eq!(phones[0].device_name, "SH-51C");
        assert!(switch.unpair_phone(&phones[0].device_id_hex).expect("unpair"));
        assert!(switch.list_paired_phones().expect("empty list").is_empty());

        switch.stop();
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn score_rank_request_keeps_shorter_prefix_candidates_below_full_span() {
        let req = RankRequestPayload {
            context_epoch: 1,
            pool_revision: 1,
            deadline_ms: 45,
            syllable_count: 4,
            normalized_pinyin: "ni hao shi jie".to_owned(),
            left_context: String::new(),
            candidates: vec![
                RankCandidatePayload {
                    stable_id: 1,
                    text: "你好世界".to_owned(),
                    base_score: -5.0,
                    base_rank: 0,
                    consumed_input_bytes: 10,
                },
                RankCandidatePayload {
                    stable_id: 2,
                    text: "你好".to_owned(),
                    base_score: -1.0,
                    base_rank: 1,
                    consumed_input_bytes: 5,
                },
            ],
        };
        let resp = score_rank_request(&req);
        assert_eq!(resp.scores.len(), 2);
        assert!(
            resp.scores[0].score > resp.scores[1].score,
            "shorter candidate outranked full-span candidate: {:?}",
            resp.scores
        );
    }

    #[test]
    fn p2p_sync_crdt_and_lua_manual_review_work_over_quic() {
        use crate::PersonalizationStateWinExt as _;
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_nanos());
        let dir = std::env::temp_dir().join(format!("cnime-p2p-crdt-{nanos}"));
        fs::create_dir_all(&dir).unwrap();
        let store_path = dir.join("user-data.dpapi");

        let (pc_store, crdt_v3_bridge) =
            crate::PersonalizationState::open_configured_with_crdt_v3(&store_path, true, None)
                .unwrap();
        let pc_store = Arc::new(pc_store);
        let lua_applied = Arc::new(Mutex::new(Option::<String>::None));

        let switch_crdt = Arc::clone(&pc_store);
        let switch_bridge = Arc::clone(&crdt_v3_bridge);
        let crdt_cb: CrdtSyncHandler =
            Arc::new(move |req| switch_bridge.execute(&switch_crdt, req));
        let switch_lua = Arc::clone(&lua_applied);
        let lua_cb: LuaApplyHandler = Arc::new(move |script| {
            *switch_lua.lock().unwrap() = Some(script.to_owned());
            Ok(())
        });

        let switch = P2pSwitch::new_with_hooks(
            dir.clone(),
            SocketAddr::from((Ipv4Addr::LOCALHOST, 0)),
            Some(crdt_cb),
            Some(lua_cb),
        );
        switch.apply(true);

        // Initialize PC creds + node_id + seed 5 selections via CRDT v3 bridge.
        let pc_creds = load_credentials(&dir.join("p2p-credentials.dpapi")).unwrap().unwrap();
        let pc_node = ime_user_data::derive_node_id(&pc_creds.device_id);
        pc_store.set_node_id(pc_node);
        let mut pc_seed_ud = ime_user_data::UserData::default();
        pc_seed_ud.set_node_id(pc_node);
        let pc_tid = pc_seed_ud
            .add_explicit(ime_user_data::TermInput::new("协同收敛", "xie tong shou lian"))
            .unwrap();
        for _ in 0..5 {
            pc_seed_ud.record_term_selection(pc_tid, 200, false);
        }
        pc_seed_ud.mark_persisted();
        let seed_batch = pc_seed_ud
            .export_sync_chunks_v2(0, None, None, None, 256 * 1024)
            .unwrap();
        crdt_v3_bridge
            .execute(
                &pc_store,
                CrdtSyncV3Request {
                    incoming_chunks_v2: seed_batch.chunks,
                    peer_since_seq: 0,
                    expected_store_id_hex: None,
                    expected_clear_epoch: None,
                    expected_clear_all_epoch: None,
                },
            )
            .unwrap();

        // Pair mobile client and record 5 selections on phone.
        let ticket_view = switch.begin_pairing_window(Duration::from_secs(60)).unwrap();
        let ticket = QrPairingTicket::from_uri(&ticket_view.uri).unwrap();
        let mobile_id = MlDsa87Identity::generate().unwrap();
        let mobile_fp48 = mobile_id.fingerprint_sha384();
        let mut mobile_ud = ime_user_data::UserData::default();
        let mobile_uuid = [0x99_u8; 16];
        mobile_ud.set_node_id(ime_user_data::derive_node_id(&mobile_uuid));
        let mob_tid = mobile_ud
            .add_explicit(ime_user_data::TermInput::new("协同收敛", "xie tong shou lian"))
            .unwrap();
        for _ in 0..5 {
            mobile_ud.record_term_selection(mob_tid, 201, false);
        }
        mobile_ud.mark_persisted();

        let confirm_thread = {
            let deadline = Instant::now() + Duration::from_secs(5);
            std::thread::spawn(move || deadline)
        };

        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let first_ack = rt.block_on(async {
            let client = P2pClient::new(
                SocketAddr::from((Ipv4Addr::LOCALHOST, 0)),
                &mobile_id,
                TrustPolicy::PairingFingerprint {
                    expected_sha384: ticket.fingerprint_sha384,
                    learned_pubkey: Arc::new(Mutex::new(None)),
                },
            )
            .unwrap();
            let conn = client.connect(ticket.addr).await.unwrap();
            let ekm = export_pairing_ekm(&conn, &ticket.nonce).unwrap();
            let proof = compute_pair_request_proof(
                &ticket.nonce,
                &ekm,
                &mobile_fp48,
                &ticket.fingerprint_sha384,
            );
            let (mut s, mut r) = conn.open_bi().await.unwrap();
            let req = PairRequestV3 {
                protocol_version: CNIME_NET_PROTOCOL_VERSION,
                device_id_hex: crate::p2p_host_bridge::encode_hex(&mobile_uuid),
                device_name: "Pixel-Test".to_owned(),
                platform: PlatformKind::Android,
                proof_b64: encode_proof_b64(&proof),
            };
            write_envelope_frame(
                &mut s,
                &SyncEnvelope {
                    kind: PAIR_REQUEST_KIND.to_owned(),
                    revision: 3,
                    body: serde_json::to_string(&req).unwrap(),
                },
            )
            .await
            .unwrap();
            s.finish().unwrap();

            for _ in 0..50 {
                if let PairingPollView::ConfirmSas { request_id, .. } = switch.poll_pairing_state() {
                    switch.respond_pairing(request_id, true).unwrap();
                    break;
                }
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
            let ack = read_envelope_frame(&mut r, MAX_PAIRING_ENVELOPE_BYTES).await.unwrap();
            assert_eq!(ack.kind, PAIR_ACK_KIND);
            let ack_body: PairAckV3 = serde_json::from_str(&ack.body).unwrap();
            assert_eq!(ack_body.protocol_version, CNIME_NET_PROTOCOL_VERSION);
            assert!(ack_body.accepted);

            // 1. CRDT v3 causal sync over QUIC bi stream (CNIMEUDZ chunks + done.v3).
            let mob_batch = mobile_ud
                .export_sync_chunks_v2(0, None, None, None, 256 * 1024)
                .unwrap();
            let (mut ss, mut sr) = conn.open_bi().await.unwrap();
            for chunk in &mob_batch.chunks {
                write_envelope_frame(
                    &mut ss,
                    &SyncEnvelope {
                        kind: SYNC_USERDATA_CHUNK_V3.to_owned(),
                        revision: 3,
                        body: serde_json::to_string(&UserDataSyncChunkV3 {
                            chunk_b64: BASE64_STD.encode(chunk),
                        })
                        .unwrap(),
                    },
                )
                .await
                .unwrap();
            }
            write_envelope_frame(
                &mut ss,
                &SyncEnvelope {
                    kind: SYNC_USERDATA_DONE_V3.to_owned(),
                    revision: 3,
                    body: serde_json::to_string(&UserDataSyncDoneV3 {
                        chunk_count: mob_batch.chunks.len() as u32,
                        since_seq: 0,
                        expected_store_id_hex: None,
                        expected_clear_epoch: None,
                        expected_clear_all_epoch: None,
                    })
                    .unwrap(),
                },
            )
            .await
            .unwrap();
            ss.finish().unwrap();

            let mut remote_chunks = Vec::new();
            let ack_done: UserDataSyncAckDoneV3 = loop {
                let env = read_envelope_frame(&mut sr, MAX_SYNC_ENVELOPE_BYTES)
                    .await
                    .unwrap();
                match env.kind.as_str() {
                    SYNC_USERDATA_ACK_CHUNK_V3 => {
                        let c: UserDataSyncAckChunkV3 = serde_json::from_str(&env.body).unwrap();
                        remote_chunks.push(BASE64_STD.decode(c.chunk_b64).unwrap());
                    }
                    SYNC_USERDATA_ACK_DONE_V3 => {
                        break serde_json::from_str(&env.body).unwrap();
                    }
                    other => panic!("unexpected sync ack envelope: {other}"),
                }
            };
            assert!(ack_done.changed);
            assert!(!ack_done.has_more);
            assert!(ack_done.batch_max_seq > 0);
            assert_eq!(ack_done.chunk_count as usize, remote_chunks.len());
            mobile_ud.apply_sync_chunks_v2(&remote_chunks).unwrap();

            // 1b. Second idempotent CRDT v3 sync at the returned watermark -> zero ping-pong chunks!
            let (mut ss2, mut sr2) = conn.open_bi().await.unwrap();
            write_envelope_frame(
                &mut ss2,
                &SyncEnvelope {
                    kind: SYNC_USERDATA_DONE_V3.to_owned(),
                    revision: 3,
                    body: serde_json::to_string(&UserDataSyncDoneV3 {
                        chunk_count: 0,
                        since_seq: ack_done.batch_max_seq,
                        expected_store_id_hex: Some(ack_done.store_id_hex.clone()),
                        expected_clear_epoch: Some(ack_done.clear_epoch),
                        expected_clear_all_epoch: Some(ack_done.clear_all_epoch),
                    })
                    .unwrap(),
                },
            )
            .await
            .unwrap();
            ss2.finish().unwrap();
            let ack_env2 = read_envelope_frame(&mut sr2, MAX_SYNC_ENVELOPE_BYTES)
                .await
                .unwrap();
            assert_eq!(ack_env2.kind, SYNC_USERDATA_ACK_DONE_V3);
            let ack_done2: UserDataSyncAckDoneV3 = serde_json::from_str(&ack_env2.body).unwrap();
            assert!(!ack_done2.changed);
            assert_eq!(ack_done2.chunk_count, 0);

            // 2. Propose Lua script -> must be queued, NEVER silently applied.
            let lua_script = "function transform_candidates(ctx, list)\n  return list\nend";
            let (mut ls, mut lr) = conn.open_bi().await.unwrap();
            write_envelope_frame(
                &mut ls,
                &SyncEnvelope {
                    kind: "sync.lua.propose.v1".to_owned(),
                    revision: 1,
                    body: serde_json::to_string(&LuaProposeReq {
                        from_device_name: "Pixel-Test".to_owned(),
                        script: lua_script.to_owned(),
                    })
                    .unwrap(),
                },
            )
            .await
            .unwrap();
            ls.finish().unwrap();
            let lua_ack = read_envelope_frame(&mut lr, MAX_PAIRING_ENVELOPE_BYTES).await.unwrap();
            assert_eq!(lua_ack.kind, "sync.lua.queued.v1");

            conn.close(0u32.into(), b"done");
            client.close();
            ack_done
        });
        let _ = confirm_thread.join();

        // Verify CRDT 5 + 5 = 10 on BOTH mobile & PC!
        assert_eq!(
            mobile_ud.query("xie tong shou lian", 4, false).unwrap()[0]
                .entry
                .selection_count,
            10
        );
        assert_eq!(
            pc_store
                .snapshot()
                .query("xie tong shou lian", 4, false)
                .unwrap()[0]
                .entry
                .selection_count,
            10
        );

        // Verify replacing PC snapshot rotates `store_id` so subsequent sync with old store_id
        // triggers a clean full resync under the rotated store_id!
        let mut restored_backup = ime_user_data::UserData::default();
        restored_backup
            .add_explicit(ime_user_data::TermInput::new("备份新词", "bei fen xin ci"))
            .unwrap();
        pc_store.replace_snapshot(restored_backup).unwrap();
        let after_restore = crdt_v3_bridge
            .execute(
                &pc_store,
                CrdtSyncV3Request {
                    incoming_chunks_v2: Vec::new(),
                    peer_since_seq: first_ack.batch_max_seq,
                    expected_store_id_hex: Some(first_ack.store_id_hex.clone()),
                    expected_clear_epoch: Some(first_ack.clear_epoch),
                    expected_clear_all_epoch: Some(first_ack.clear_all_epoch),
                },
            )
            .unwrap();
        let CrdtSyncV3Response::Ok {
            digest,
            outgoing_chunks_v2,
            ..
        } = after_restore
        else {
            panic!("expected Ok full resync after store_id rotation");
        };
        assert_ne!(digest.store_id_hex, first_ack.store_id_hex);
        assert!(!outgoing_chunks_v2.is_empty());

        // Verify Lua proposal is NOT applied yet, hash-mismatch is rejected, then apply explicitly!
        assert!(lua_applied.lock().unwrap().is_none());
        assert!(!dir.join("rules.lua").exists());
        let status = switch.hub_account_status().unwrap();
        let pending = status.pending_lua.expect("pending lua");
        assert!(!switch.respond_pending_lua(true, &"00".repeat(48)).unwrap());
        assert!(switch.hub_account_status().unwrap().pending_lua.is_some());
        assert!(switch.respond_pending_lua(true, &pending.sha384_hex).unwrap());
        assert!(lua_applied.lock().unwrap().is_some());
        assert!(dir.join("rules.lua").is_file());

        switch.stop();
        drop(switch);
        drop(pc_store);

        // Verify disk snapshot persisted the rotated backup state cleanly.
        let reopened = crate::user_data_store::UserDataStore::open(&store_path).unwrap();
        assert_eq!(reopened.data().store_id_hex(), digest.store_id_hex);
        assert_eq!(
            reopened.data().query("bei fen xin ci", 4, false).unwrap().len(),
            1
        );
        drop(reopened);
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn p2p_clipboard_sync_opt_in_push_latest_and_disabled_rejection_over_quic() {
        let dir = std::env::temp_dir().join(format!(
            "cnime-p2p-clip-{}",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::create_dir_all(&dir).unwrap();

        let mobile_id = MlDsa87Identity::generate().unwrap();
        let switch = P2pSwitch::new(dir.clone(), SocketAddr::from((Ipv4Addr::LOCALHOST, 0)));
        // Default clipboard_sync = false, port_mapping = false!
        switch.apply_collaboration_config(true, false, false);
        let ticket = switch.begin_pairing_window(Duration::from_secs(60)).unwrap();
        let parsed = QrPairingTicket::from_uri(&ticket.uri).unwrap();
        let server_addr = switch.listen_addr().unwrap();

        let switch_confirm = switch.clone_control_handle();
        let confirm_thread = thread::spawn(move || {
            for _ in 0..80 {
                if let PairingPollView::ConfirmSas { request_id, .. } =
                    switch_confirm.poll_pairing_state()
                {
                    let _ = switch_confirm.respond_pairing(request_id, true);
                    break;
                }
                thread::sleep(Duration::from_millis(25));
            }
        });

        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let pc_pubkey = rt.block_on(async {
            let learned_pk = Arc::new(Mutex::new(None));
            let client = P2pClient::new(
                SocketAddr::from((Ipv4Addr::LOCALHOST, 0)),
                &mobile_id,
                TrustPolicy::PairingFingerprint {
                    expected_sha384: parsed.fingerprint_sha384,
                    learned_pubkey: Arc::clone(&learned_pk),
                },
            )
            .unwrap();
            let conn = client.connect(server_addr).await.unwrap();
            let ekm = export_pairing_ekm(&conn, &parsed.nonce).unwrap();
            let proof = compute_pair_request_proof(
                &parsed.nonce,
                &ekm,
                &mobile_id.fingerprint_sha384(),
                &parsed.fingerprint_sha384,
            );
            let (mut s, mut r) = conn.open_bi().await.unwrap();
            write_envelope_frame(
                &mut s,
                &SyncEnvelope {
                    kind: PAIR_REQUEST_KIND.to_owned(),
                    revision: 3,
                    body: serde_json::to_string(&PairRequestV3 {
                        protocol_version: CNIME_NET_PROTOCOL_VERSION,
                        device_id_hex: "11223344556677889900aabbccddeeff".to_owned(),
                        device_name: "Pixel-Clip".to_owned(),
                        platform: PlatformKind::Android,
                        proof_b64: encode_proof_b64(&proof),
                    })
                    .unwrap(),
                },
            )
            .await
            .unwrap();
            s.finish().unwrap();
            let ack = read_envelope_frame(&mut r, MAX_PAIRING_ENVELOPE_BYTES)
                .await
                .unwrap();
            assert_eq!(ack.kind, PAIR_ACK_KIND);
            let ack_body: PairAckV3 = serde_json::from_str(&ack.body).unwrap();
            assert_eq!(ack_body.protocol_version, CNIME_NET_PROTOCOL_VERSION);
            assert!(ack_body.accepted);
            let pk = learned_pk.lock().unwrap().unwrap();
            conn.close(0u32.into(), b"paired");
            client.close();
            pk
        });
        let _ = confirm_thread.join();

        rt.block_on(async {
            let client = P2pClient::new(
                SocketAddr::from((Ipv4Addr::LOCALHOST, 0)),
                &mobile_id,
                TrustPolicy::PinnedPubkeys(vec![pc_pubkey]),
            )
            .unwrap();
            let conn = client.connect(server_addr).await.unwrap();

            // 1. Disabled by default: probe reports false and latest/push return sync.clipboard.disabled.v1.
            let (_, pong_off) = ime_p2p_quic::probe_peer_rtt(&conn, Duration::from_secs(2))
                .await
                .unwrap();
            assert!(!pong_off.clipboard_sync_enabled);

            let (mut ls, mut lr) = conn.open_bi().await.unwrap();
            write_envelope_frame_with_limit(
                &mut ls,
                &SyncEnvelope {
                    kind: CLIPBOARD_LATEST_KIND.to_owned(),
                    revision: 1,
                    body: r#"{"last_seen_sha384_hex":""}"#.to_owned(),
                },
                MAX_PROBE_ENVELOPE_BYTES,
            )
            .await
            .unwrap();
            ls.finish().unwrap();
            let disabled_resp = read_envelope_frame(&mut lr, MAX_PROBE_ENVELOPE_BYTES)
                .await
                .unwrap();
            assert_eq!(disabled_resp.kind, CLIPBOARD_DISABLED_KIND);

            // 2. Enable clipboard_sync live -> probe reports true, PC local copy pushes to phone!
            switch.apply_collaboration_config(true, true, false);
            let (_, pong_on) = ime_p2p_quic::probe_peer_rtt(&conn, Duration::from_secs(2))
                .await
                .unwrap();
            assert!(pong_on.clipboard_sync_enabled);

            // Simulate a PC local copy and verify live push over BiDi stream.
            switch.push_local_clipboard_text("来自 PC 的端到端加密剪贴板");
            let (mut ps, mut pr) = tokio::time::timeout(Duration::from_secs(3), conn.accept_bi())
                .await
                .expect("push stream arrived")
                .unwrap();
            let pushed = read_envelope_frame(&mut pr, MAX_CLIPBOARD_ENVELOPE_BYTES)
                .await
                .unwrap();
            assert_eq!(pushed.kind, CLIPBOARD_SYNC_KIND);
            let item: ClipboardSyncItemV1 = serde_json::from_str(&pushed.body).unwrap();
            assert_eq!(item.text, "来自 PC 的端到端加密剪贴板");
            assert!(item.validate().is_ok());
            write_envelope_frame_with_limit(
                &mut ps,
                &SyncEnvelope {
                    kind: CLIPBOARD_ACK_KIND.to_owned(),
                    revision: 1,
                    body: r#"{"accepted":true}"#.to_owned(),
                },
                MAX_PROBE_ENVELOPE_BYTES,
            )
            .await
            .unwrap();
            let _ = ps.finish();

            // 3. Cold-wake latest pull: empty hash returns item; matching hash returns empty.
            let (mut s1, mut r1) = conn.open_bi().await.unwrap();
            write_envelope_frame_with_limit(
                &mut s1,
                &SyncEnvelope {
                    kind: CLIPBOARD_LATEST_KIND.to_owned(),
                    revision: 1,
                    body: r#"{"last_seen_sha384_hex":""}"#.to_owned(),
                },
                MAX_PROBE_ENVELOPE_BYTES,
            )
            .await
            .unwrap();
            s1.finish().unwrap();
            let latest_hit = read_envelope_frame(&mut r1, MAX_CLIPBOARD_ENVELOPE_BYTES)
                .await
                .unwrap();
            assert_eq!(latest_hit.kind, CLIPBOARD_SYNC_KIND);

            let (mut s2, mut r2) = conn.open_bi().await.unwrap();
            write_envelope_frame_with_limit(
                &mut s2,
                &SyncEnvelope {
                    kind: CLIPBOARD_LATEST_KIND.to_owned(),
                    revision: 1,
                    body: serde_json::to_string(&ClipboardSyncLatestReqV1 {
                        last_seen_sha384_hex: item.sha384_hex.clone(),
                    })
                    .unwrap(),
                },
                MAX_PROBE_ENVELOPE_BYTES,
            )
            .await
            .unwrap();
            s2.finish().unwrap();
            let latest_empty = read_envelope_frame(&mut r2, MAX_PROBE_ENVELOPE_BYTES)
                .await
                .unwrap();
            assert_eq!(latest_empty.kind, CLIPBOARD_EMPTY_KIND);

            conn.close(0u32.into(), b"done");
            client.close();
        });

        switch.stop();
        drop(switch);
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn win_host_p2p_diag_logger_respects_toggle_and_writes_cat_p2p_to_runtime_diag_log() {
        static DIAG_TEST_LOCK: std::sync::OnceLock<Mutex<()>> = std::sync::OnceLock::new();
        let _guard = DIAG_TEST_LOCK
            .get_or_init(|| Mutex::new(()))
            .lock()
            .unwrap_or_else(|e| e.into_inner());

        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_nanos());
        let dir = std::env::temp_dir().join(format!(
            "cnime-p2p-diag-log-{}-{nanos}",
            std::process::id()
        ));
        fs::create_dir_all(&dir).unwrap();
        let log_dir = crate::diag_log::log_dir_for(&dir);
        let log_file = log_dir.join(crate::diag_log::HOST_LOG_FILE);

        let logger = WinHostP2pDiagLogger;

        // 1. Disabled by default (unless CNIME_DIAG_LOG env override is explicitly active):
        //    is_enabled() is false and log_event() writes nothing (no file created).
        crate::diag_log::init(Some(&dir), false);
        if !crate::diag_log::env_override() {
            assert!(!logger.is_enabled());
            logger.log_event(
                P2pDiagLevel::Info,
                "disabled_event_must_not_write",
                "port=1234",
            );
            crate::diag_log::flush();
            assert!(
                !log_file.exists(),
                "runtime-diag.log must not be created while diagnostic_log is off"
            );
        }

        // 2. Turn diagnostic_log on: direct logger levels + real P2pSwitch constructors emit cat=p2p.
        crate::diag_log::set_config_enabled(true);
        assert!(logger.is_enabled());
        logger.log_event(
            P2pDiagLevel::Info,
            "signal_connected",
            "node_id=jp1 migrated=false",
        );
        logger.log_event(
            P2pDiagLevel::Warn,
            "signal_connect_failed",
            "node_id=jp1 err_kind=tls http_status=0",
        );
        logger.log_event(
            P2pDiagLevel::Error,
            "relay_bridge_closed",
            "peer_id_short=deadbeef relay_id=jp1 reason=connect_failed",
        );

        let switch_new = P2pSwitch::new(dir.clone(), SocketAddr::from((Ipv4Addr::LOCALHOST, 0)));
        switch_new.apply(true);
        let port_new = switch_new.listen_addr().expect("switch_new listening").port();
        switch_new.apply(false);

        let switch_hooks = P2pSwitch::new_with_all_hooks(
            dir.clone(),
            SocketAddr::from((Ipv4Addr::LOCALHOST, 0)),
            None,
            None,
            None,
        );
        switch_hooks.apply(true);
        let port_hooks = switch_hooks
            .listen_addr()
            .expect("switch_hooks listening")
            .port();
        switch_hooks.apply(false);

        crate::diag_log::flush();

        // 3. Turn diagnostic_log back off: subsequent events are suppressed.
        crate::diag_log::set_config_enabled(false);
        crate::diag_log::flush();
        if !crate::diag_log::env_override() {
            assert!(!logger.is_enabled());
            logger.log_event(
                P2pDiagLevel::Info,
                "after_disable_must_not_write",
                "port=9999",
            );
            crate::diag_log::flush();
        }

        let content = fs::read_to_string(&log_file).expect("read runtime-diag.log");
        assert!(
            content.contains("lvl=INFO")
                && content.contains("cat=p2p event=signal_connected node_id=jp1 migrated=false"),
            "missing INFO cat=p2p event in log:\n{content}"
        );
        assert!(
            content.contains("lvl=WARN")
                && content.contains(
                    "cat=p2p event=signal_connect_failed node_id=jp1 err_kind=tls http_status=0"
                ),
            "missing WARN cat=p2p event in log:\n{content}"
        );
        assert!(
            content.contains("lvl=ERROR")
                && content.contains(
                    "cat=p2p event=relay_bridge_closed peer_id_short=deadbeef relay_id=jp1 reason=connect_failed"
                ),
            "missing ERROR cat=p2p event in log:\n{content}"
        );
        assert!(
            content.contains(&format!("cat=p2p event=listen_started port={port_new}"))
                && content.contains(&format!("cat=p2p event=listen_stopped port={port_new}")),
            "P2pSwitch::new did not emit listen_started/listen_stopped via WinHostP2pDiagLogger:\n{content}"
        );
        assert!(
            content.contains(&format!("cat=p2p event=listen_started port={port_hooks}"))
                && content.contains(&format!("cat=p2p event=listen_stopped port={port_hooks}")),
            "P2pSwitch::new_with_all_hooks did not emit listen_started/listen_stopped via WinHostP2pDiagLogger:\n{content}"
        );
        if !crate::diag_log::env_override() {
            assert!(!content.contains("disabled_event_must_not_write"));
            assert!(!content.contains("after_disable_must_not_write"));
        }

        // 4. Verify credentials / sensitive tokens never appear in runtime-diag.log.
        if let Some(creds) = load_credentials(&dir.join("p2p-credentials.dpapi")).unwrap() {
            assert!(
                !content.contains(&encode_hex(&creds.device_id)),
                "full device_id must never be logged in runtime-diag.log"
            );
            assert!(
                !content.contains(&encode_hex(&creds.mldsa87_seed)),
                "mldsa87_seed must never be logged in runtime-diag.log"
            );
        }

        // 5. Verify zero extra log files were created in logs/ (only runtime-diag.log).
        let files: Vec<String> = fs::read_dir(&log_dir)
            .unwrap()
            .filter_map(|e| e.ok())
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .collect();
        assert_eq!(
            files,
            vec![crate::diag_log::HOST_LOG_FILE.to_owned()],
            "P2P diagnostics must reuse runtime-diag.log with zero extra log files"
        );

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn v2_protocol_error_formatters_and_reconnect_stop_gates_cover_mismatch_and_quota() {
        assert_eq!(local_net_protocol_version(), 2);

        // QR pre-pairing version check messages (explicitly naming which side needs upgrading).
        assert_eq!(
            format_pairing_qr_version_error(&PairingQrVersionCheck::CompatibleV2),
            None
        );
        let remote_old = format_pairing_qr_version_error(&PairingQrVersionCheck::RemoteTooOld {
            local_pv: 2,
            remote_pv: Some(1),
        })
        .expect("remote old error");
        assert!(remote_old.contains("对端") && remote_old.contains("v1") && remote_old.contains("v2"));
        let local_old = format_pairing_qr_version_error(&PairingQrVersionCheck::LocalTooOld {
            local_pv: 2,
            remote_pv: 3,
        })
        .expect("local old error");
        assert!(local_old.contains("本机") && local_old.contains("v3") && local_old.contains("升级"));
        let malformed = format_pairing_qr_version_error(&PairingQrVersionCheck::Malformed {
            reason: "secret-nonce-must-not-echo".to_owned(),
        })
        .expect("malformed error");
        assert!(!malformed.contains("secret-nonce-must-not-echo"));

        // HubError classification & stop-reconnect gates.
        let hub_426_mismatch = HubError::Status {
            status: 426,
            code: CNIME_PROTOCOL_MISMATCH_CODE.to_owned(),
            message: "require v2".to_owned(),
            retry_after_secs: None,
        };
        assert!(should_stop_reconnect_for_hub_error(&hub_426_mismatch));
        assert!(format_hub_error_zh(&hub_426_mismatch).contains("426"));

        let hub_426_proxy = HubError::Status {
            status: 426,
            code: "upgrade_required".to_owned(),
            message: "proxy stripped Upgrade".to_owned(),
            retry_after_secs: None,
        };
        assert!(!should_stop_reconnect_for_hub_error(&hub_426_proxy));
        assert!(format_hub_error_zh(&hub_426_proxy).contains("代理"));

        let hub_429 = HubError::Status {
            status: 429,
            code: "daily_quota_exceeded".to_owned(),
            message: "quota".to_owned(),
            retry_after_secs: Some(300),
        };
        assert!(should_stop_reconnect_for_hub_error(&hub_429));
        let msg_429 = format_hub_error_zh(&hub_429);
        assert!(msg_429.contains("429") && msg_429.contains("300"));

        let hub_503_fuse = HubError::Status {
            status: 503,
            code: "monthly_fuse_tripped".to_owned(),
            message: "fuse".to_owned(),
            retry_after_secs: Some(600),
        };
        assert!(should_stop_reconnect_for_hub_error(&hub_503_fuse));
        assert!(format_hub_error_zh(&hub_503_fuse).contains("熔断"));

        // RelayError classification & stop-reconnect gates (426 / 4004 / 429 / 4008 / 503 / 4009).
        let relay_426 = RelayError::HttpStatus {
            status: 426,
            code: CNIME_PROTOCOL_MISMATCH_CODE.to_owned(),
            retry_after_secs: None,
        };
        assert!(should_stop_reconnect_for_relay_error(&relay_426));
        assert!(format_relay_error_zh(&relay_426).contains("冷却"));

        let relay_4004 = RelayError::Closed {
            code: Some(WS_CLOSE_PROTOCOL_MISMATCH),
            reason: "protocol_version_mismatch".to_owned(),
        };
        assert!(should_stop_reconnect_for_relay_error(&relay_4004));
        assert!(format_relay_error_zh(&relay_4004).contains("4004"));

        let relay_4008 = RelayError::Closed {
            code: Some(WS_CLOSE_DAILY_QUOTA_EXCEEDED),
            reason: "daily_quota_exceeded".to_owned(),
        };
        assert!(should_stop_reconnect_for_relay_error(&relay_4008));
        assert!(format_relay_error_zh(&relay_4008).contains("4008"));

        let relay_4009 = RelayError::Closed {
            code: Some(WS_CLOSE_MONTHLY_FUSE_TRIPPED),
            reason: "monthly_fuse_tripped".to_owned(),
        };
        assert!(should_stop_reconnect_for_relay_error(&relay_4009));
        assert!(format_relay_error_zh(&relay_4009).contains("4009"));

        let relay_426_proxy = RelayError::HttpStatus {
            status: 426,
            code: "upgrade_required".to_owned(),
            retry_after_secs: None,
        };
        assert!(!should_stop_reconnect_for_relay_error(&relay_426_proxy));
        assert!(format_relay_error_zh(&relay_426_proxy).contains("upgrade_required"));

        // TransportError::ProtocolVersionMismatch (ALPN None must not guess remote version).
        let alpn_err = TransportError::ProtocolVersionMismatch {
            local: 2,
            remote: None,
        };
        let alpn_msg = format_transport_error_zh(&alpn_err);
        assert!(alpn_msg.contains("ALPN") && alpn_msg.contains("v2"));
        assert!(!alpn_msg.contains("v1"));
    }

    #[test]
    fn p2p_switch_rejects_mismatched_pair_request_v3_without_burning_window() {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_nanos());
        let dir = std::env::temp_dir().join(format!(
            "cnime-p2p-mismatch-pair-{}-{nanos}",
            std::process::id()
        ));
        fs::create_dir_all(&dir).unwrap();
        let switch = P2pSwitch::new(dir.clone(), SocketAddr::from((Ipv4Addr::LOCALHOST, 0)));
        switch.apply(true);

        let ticket_view = switch
            .begin_pairing_window(Duration::from_secs(120))
            .expect("begin pairing");
        assert_eq!(
            inspect_pairing_qr_version(&ticket_view.uri),
            PairingQrVersionCheck::CompatibleV2
        );
        let ticket = QrPairingTicket::from_uri(&ticket_view.uri).expect("parse ticket");

        let mobile_id = MlDsa87Identity::generate().expect("mobile id");
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("rt");
        rt.block_on(async {
            let client = P2pClient::new(
                SocketAddr::from((Ipv4Addr::LOCALHOST, 0)),
                &mobile_id,
                TrustPolicy::PairingFingerprint {
                    expected_sha384: ticket.fingerprint_sha384,
                    learned_pubkey: Arc::new(Mutex::new(None)),
                },
            )
            .expect("client");
            let conn = client.connect(ticket.addr).await.expect("connect");
            let (mut send, mut recv) = conn.open_bi().await.expect("open_bi");
            let wrong_req = PairRequestV3 {
                protocol_version: 99,
                device_id_hex: "aa".repeat(16),
                device_name: "Future-Phone".to_owned(),
                platform: PlatformKind::Android,
                proof_b64: encode_proof_b64(&[0x33; 48]),
            };
            write_envelope_frame(
                &mut send,
                &SyncEnvelope {
                    kind: PAIR_REQUEST_KIND.to_owned(),
                    revision: 3,
                    body: serde_json::to_string(&wrong_req).unwrap(),
                },
            )
            .await
            .expect("write wrong req");
            send.finish().expect("finish");

            let ack_env = read_envelope_frame(&mut recv, MAX_PAIRING_ENVELOPE_BYTES)
                .await
                .expect("read mismatch ack");
            assert_eq!(ack_env.kind, PAIR_ACK_KIND);
            let ack: PairAckV3 = serde_json::from_str(&ack_env.body).expect("parse ack");
            assert!(!ack.accepted);
            assert_eq!(ack.protocol_version, CNIME_NET_PROTOCOL_VERSION);
            assert_eq!(ack.reason.as_deref(), Some(CNIME_PROTOCOL_MISMATCH_CODE));

            conn.close(0u32.into(), b"done");
            client.close();
        });

        // Pairing window MUST remain Waiting (never burned by a protocol-mismatched peer).
        assert!(matches!(
            switch.poll_pairing_state(),
            PairingPollView::Waiting { .. }
        ));

        switch.stop();
        let _ = fs::remove_dir_all(&dir);
    }
}
