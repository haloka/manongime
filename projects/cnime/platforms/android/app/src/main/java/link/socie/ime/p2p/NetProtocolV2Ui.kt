package link.socie.ime.p2p

import uniffi.ime_ffi.FfiPairingQrVersionStatus

/**
 * Pure-JVM presentation, error-classification, and pre-check dispatch helpers for the pure `v2`
 * network protocol (`CNIME_NET_PROTOCOL_VERSION = 2`).
 *
 * Kept free of Android `View`/`Context` dependencies so every QR pre-check branch, HTTP `426` /
 * WS `4004`/`4008`/`4009` classification, legacy `v1` credential detection, and mDNS TXT filter
 * is deterministically unit-tested on the host JVM.
 */
object NetProtocolV2Ui {
    const val EXPECTED_NET_PROTOCOL_VERSION = 2
    const val MDNS_TXT_VERSION_VALUE = "3"
    const val MDNS_TXT_PV_VALUE = "2"

    data class PairingQrPrecheckDecision(
        val allowed: Boolean,
        val title: String,
        val message: String,
    )

    enum class HubErrorKind(val shouldStopRetrying: Boolean) {
        PROTOCOL_VERSION_MISMATCH(true),
        DAILY_QUOTA_EXCEEDED(true),
        MONTHLY_FUSE_TRIPPED(true),
        LEGACY_CREDENTIALS(true),
        FUTURE_CREDENTIALS(true),
        OTHER(false),
    }

    enum class CredentialsVersionStatus {
        COMPATIBLE_V2,
        LEGACY_TOO_OLD,
        FUTURE_TOO_NEW,
        OTHER_ERROR,
    }

    data class CredentialsErrorClassification(
        val status: CredentialsVersionStatus,
        val foundVersion: Int? = null,
    )

    data class TopBarOfflineChip(
        val text: String,
        val compactText: String,
        val contentDescription: String,
    )

    private val CREDENTIALS_VERSION_REGEX =
        Regex("""unsupported\s+(?:credentials\s+version|trusted\s+peer\s+protocol_version)\s+(\d+)""")

    data class ErrorDialogContent(
        val title: String,
        val message: String,
        val stopRetrying: Boolean,
    )

    data class FailReasonBanner(
        val title: String,
        val body: String,
    )

    fun formatProtocolVersionBadge(localPv: Int = EXPECTED_NET_PROTOCOL_VERSION): String =
        "v${localPv.coerceAtLeast(1)}"

    fun formatProtocolHeaderBadge(localPv: Int = EXPECTED_NET_PROTOCOL_VERSION): String =
        "协议 v${localPv.coerceAtLeast(1)}"

    /**
     * Evaluates the zero-packet Rust [FfiPairingQrVersionStatus] result into an allow/block
     * decision with clear Chinese upgrade guidance specifying which side must upgrade.
     *
     * Never reflects untrusted raw URI fragments/tokens back into user-facing text (`SAFE-001`).
     */
    fun evaluatePairingQrVersion(status: FfiPairingQrVersionStatus): PairingQrPrecheckDecision =
        when (status) {
            is FfiPairingQrVersionStatus.CompatibleV2 -> PairingQrPrecheckDecision(
                allowed = true,
                title = "",
                message = "",
            )
            is FfiPairingQrVersionStatus.RemoteTooOld -> {
                val remoteVersion = status.remotePv?.toInt() ?: 1
                val localVersion = status.localPv.toInt()
                PairingQrPrecheckDecision(
                    allowed = false,
                    title = "电脑端协议版本过旧",
                    message = "电脑端协议版本过旧（v$remoteVersion），请升级电脑端码农输入法至 v$localVersion 后重新生成配对二维码。",
                )
            }
            is FfiPairingQrVersionStatus.LocalTooOld -> {
                val localVersion = status.localPv.toInt()
                val remoteVersion = status.remotePv.toInt()
                PairingQrPrecheckDecision(
                    allowed = false,
                    title = "手机端协议版本过旧",
                    message = "手机端协议版本过旧（v$localVersion），请升级手机端至 v$remoteVersion 后再重新配对。",
                )
            }
            is FfiPairingQrVersionStatus.Malformed -> PairingQrPrecheckDecision(
                allowed = false,
                title = "配对二维码或链接无效",
                message = "二维码或配对链接格式无效，请确认已扫描或复制电脑端最新生成的完整配对链接后重试。",
            )
        }

    /**
     * Validates mDNS TXT `v=3` & `pv=2` strictly before passing to Rust `matchMdnsPeerTagV2`.
     * Single incompatible broadcasts (including forged `pv=99`) are silently ignored with zero
     * state persistence.
     */
    fun isCompatibleMdnsTxt(txtV: String?, txtPv: String?): Boolean =
        txtV?.trim() == MDNS_TXT_VERSION_VALUE && txtPv?.trim() == MDNS_TXT_PV_VALUE

    /**
     * Classifies an FFI credentials-loading error into strictly `< localPv` legacy credentials,
     * strictly `> localPv` future credentials (which MUST NOT be overwritten or deleted), or
     * another transient/unexpected error.
     */
    fun classifyCredentialsError(
        rawMessage: String?,
        localPv: Int = EXPECTED_NET_PROTOCOL_VERSION,
    ): CredentialsErrorClassification {
        val msg = rawMessage?.lowercase().orEmpty()
        if (msg.isEmpty()) return CredentialsErrorClassification(CredentialsVersionStatus.OTHER_ERROR)
        val match = CREDENTIALS_VERSION_REGEX.find(msg)
        if (match != null) {
            val found = match.groupValues.getOrNull(1)?.toIntOrNull()
            if (found != null) {
                return when {
                    found < localPv -> CredentialsErrorClassification(
                        CredentialsVersionStatus.LEGACY_TOO_OLD,
                        foundVersion = found,
                    )
                    found > localPv -> CredentialsErrorClassification(
                        CredentialsVersionStatus.FUTURE_TOO_NEW,
                        foundVersion = found,
                    )
                    else -> CredentialsErrorClassification(
                        CredentialsVersionStatus.OTHER_ERROR,
                        foundVersion = found,
                    )
                }
            }
        }
        return CredentialsErrorClassification(CredentialsVersionStatus.OTHER_ERROR)
    }

    /**
     * Returns `true` ONLY when an FFI error string explicitly identifies a legacy `< localPv`
     * `DeviceCredentialsBlob` or `TrustedPeer` record. Future `> localPv` blobs and transient
     * errors return `false` so they are never accidentally wiped.
     */
    fun isLegacyCredentialsError(
        rawMessage: String?,
        localPv: Int = EXPECTED_NET_PROTOCOL_VERSION,
    ): Boolean = classifyCredentialsError(rawMessage, localPv).status == CredentialsVersionStatus.LEGACY_TOO_OLD

    /**
     * Returns `true` when an FFI error string identifies a future `> localPv` credentials blob
     * (e.g. after downgrading from v3 back to v2), which must be preserved on disk.
     */
    fun isFutureCredentialsError(
        rawMessage: String?,
        localPv: Int = EXPECTED_NET_PROTOCOL_VERSION,
    ): Boolean = classifyCredentialsError(rawMessage, localPv).status == CredentialsVersionStatus.FUTURE_TOO_NEW

    /**
     * Guards automatic credential rotation during explicit re-pairing / Hub linking:
     * only confirmed legacy `< localPv` blobs may be rotated; future `> localPv` blobs and
     * transient/unknown errors must never be overwritten.
     */
    fun shouldRotateCredentialsOnError(
        rawMessage: String?,
        localPv: Int = EXPECTED_NET_PROTOCOL_VERSION,
    ): Boolean = isLegacyCredentialsError(rawMessage, localPv)

    /**
     * Classifies Hub / Relay / WebSocket errors from Rust FFI strings.
     *
     * Strictly distinguishes `426 protocol_version_mismatch` / WS `4004` from a middlebox proxy
     * stripping `Upgrade: websocket` (`426 upgrade_required`).
     */
    fun classifyHubOrRelayError(
        rawMessage: String?,
        localPv: Int = EXPECTED_NET_PROTOCOL_VERSION,
    ): HubErrorKind {
        val raw = rawMessage.orEmpty()
        val msg = raw.lowercase()
        if (msg.isEmpty()) return HubErrorKind.OTHER

        when (classifyCredentialsError(raw, localPv).status) {
            CredentialsVersionStatus.LEGACY_TOO_OLD -> return HubErrorKind.LEGACY_CREDENTIALS
            CredentialsVersionStatus.FUTURE_TOO_NEW -> return HubErrorKind.FUTURE_CREDENTIALS
            CredentialsVersionStatus.COMPATIBLE_V2,
            CredentialsVersionStatus.OTHER_ERROR,
            -> Unit
        }

        val isExplicitProtoMismatch = msg.contains("protocol_version_mismatch") ||
            msg.contains("ws close 4004") ||
            msg.contains("closed (4004)") ||
            msg.contains("close code 4004") ||
            raw.contains("双端网络协议版本不匹配") ||
            raw.contains("双端协议版本不匹配") ||
            raw.contains("协议版本不兼容") ||
            raw.contains("协议版本过旧")
        if (isExplicitProtoMismatch) {
            return HubErrorKind.PROTOCOL_VERSION_MISMATCH
        }

        // `426 upgrade_required` without `protocol_version_mismatch` is a proxy Upgrade-header
        // error, not an authoritative protocol mismatch.
        val isDailyQuota = msg.contains("daily_quota_exceeded") ||
            msg.contains("closed (4008)") ||
            msg.contains("ws close 4008") ||
            msg.contains("close code 4008")
        if (isDailyQuota) {
            return HubErrorKind.DAILY_QUOTA_EXCEEDED
        }

        val isMonthlyFuse = msg.contains("monthly_fuse_tripped") ||
            msg.contains("quota_table_full") ||
            msg.contains("closed (4009)") ||
            msg.contains("ws close 4009") ||
            msg.contains("close code 4009")
        if (isMonthlyFuse) {
            return HubErrorKind.MONTHLY_FUSE_TRIPPED
        }

        return HubErrorKind.OTHER
    }

    fun formatHubOrRelayErrorDialog(
        rawMessage: String?,
        localPv: Int = EXPECTED_NET_PROTOCOL_VERSION,
    ): ErrorDialogContent {
        val pv = localPv.coerceAtLeast(1)
        val credCls = classifyCredentialsError(rawMessage, pv)
        return when (classifyHubOrRelayError(rawMessage, pv)) {
            HubErrorKind.PROTOCOL_VERSION_MISMATCH -> ErrorDialogContent(
                title = "网络协议版本不匹配（426 / 4004）",
                message = "当前手机端网络协议为 v$pv，服务端或对端协议版本不匹配，已停止自动重试。请将手机端与电脑端码农输入法均升级至最新版本后重试。",
                stopRetrying = true,
            )
            HubErrorKind.DAILY_QUOTA_EXCEEDED -> ErrorDialogContent(
                title = "今日云端中继配额已用尽（4008）",
                message = "当前账号今日在云端中继节点的流量配额已达上限，已暂停中继重试。局域网直连、IPv6/打洞与本机输入不受影响，配额将在次日 UTC 00:00 自动恢复。",
                stopRetrying = true,
            )
            HubErrorKind.MONTHLY_FUSE_TRIPPED -> ErrorDialogContent(
                title = "云端中继节点已熔断保护（4009）",
                message = "云端中继节点已触发月度流量硬熔断或会话容量保护，已暂停自动重试。局域网直连与本机输入不受影响，请稍后再试。",
                stopRetrying = true,
            )
            HubErrorKind.LEGACY_CREDENTIALS -> {
                val found = credCls.foundVersion ?: 1
                ErrorDialogContent(
                    title = "本地旧版（v$found）凭据已失效",
                    message = "检测到旧版（v$found）设备凭据，当前纯血 v$pv 协议不再兼容旧凭据。请先重置旧凭据，再重新扫码配对电脑或重新绑定 imehub 跨网账号。",
                    stopRetrying = true,
                )
            }
            HubErrorKind.FUTURE_CREDENTIALS -> {
                val found = credCls.foundVersion ?: (pv + 1)
                ErrorDialogContent(
                    title = "本地凭据版本高于当前应用（v$found）",
                    message = "检测到更新版本（v$found）创建的本地设备凭据，为保护数据未做清理或覆盖。请将手机端码农输入法升级至最新版本后再继续使用。",
                    stopRetrying = true,
                )
            }
            HubErrorKind.OTHER -> ErrorDialogContent(
                title = "连接未完成",
                message = rawMessage?.takeIf { it.isNotBlank() } ?: "请检查网络连接后重试。",
                stopRetrying = false,
            )
        }
    }

    /**
     * Concise TopBar status chip for terminal/suppressed offline states so the user sees an
     * actionable Chinese badge (`协议不匹配` / `配额已满` / `中继熔断`) instead of a misleading
     * generic retry prompt.
     */
    fun topBarOfflineChipForFailReason(failReason: String?): TopBarOfflineChip? = when (failReason?.trim()) {
        "protocol_version_mismatch" -> TopBarOfflineChip(
            text = "协议不匹配 · 需升级",
            compactText = "需升级",
            contentDescription = "网络协议版本不匹配，请升级双端至 v2 后重试，长按进入协同设置",
        )
        "daily_quota_exceeded" -> TopBarOfflineChip(
            text = "配额已满 · 点按",
            compactText = "配额已满",
            contentDescription = "今日云端中继配额已用尽，局域网直连不受影响，点按可重探直连，长按进入协同设置",
        )
        "monthly_fuse_tripped" -> TopBarOfflineChip(
            text = "中继熔断 · 点按",
            compactText = "中继熔断",
            contentDescription = "云端中继节点已熔断保护，局域网直连不受影响，点按可重探直连，长按进入协同设置",
        )
        else -> null
    }

    fun shouldSuppressAutoRetry(failReason: String?): Boolean = when (failReason?.trim()) {
        "protocol_version_mismatch",
        "daily_quota_exceeded",
        "monthly_fuse_tripped",
        -> true
        else -> false
    }

    fun describeFailReasonShort(slug: String): String = when (slug) {
        "protocol_version_mismatch" -> "协议版本不匹配（需同为 v2）· 请升级电脑端或手机端"
        "daily_quota_exceeded" -> "今日中继配额已用尽（4008）· 已暂停中继重试"
        "monthly_fuse_tripped" -> "中继节点已熔断保护（4009）· 仅用直连或本机"
        "peer_offline" -> "暂未发现电脑在线 · 点按可重试"
        "relay_pair_timeout" -> "中继配对超时 · 请检查电脑协同"
        "relay_unreachable" -> "云端中继节点暂不可达 · 点按可重试"
        "stun_blocked" -> "UDP 打洞受限 · 等待下次重试"
        "symmetric_nat" -> "跨网穿透受限 · 等待下次重试"
        "lan_timeout" -> "局域网未响应 · 等待下次重试"
        "dial_failed" -> "暂未连上电脑 · 点按可立即重试"
        else -> ""
    }

    fun describeFailReasonBanner(
        slug: String?,
        localPv: Int = EXPECTED_NET_PROTOCOL_VERSION,
    ): FailReasonBanner? {
        val pv = localPv.coerceAtLeast(1)
        return when (slug?.trim()) {
            "protocol_version_mismatch" -> FailReasonBanner(
                title = "协议版本不匹配（426 / 4004）",
                body = "当前手机端为协议 v$pv，检测到云端节点或电脑端版本不兼容，已停止自动重试。请确保双端均已升级至最新 v$pv 版本后点按重连。",
            )
            "daily_quota_exceeded" -> FailReasonBanner(
                title = "今日云端中继配额已满（4008）",
                body = "已暂停云端中继重试，局域网直连与本机输入不受影响，配额将在次日 UTC 00:00 自动重置。",
            )
            "monthly_fuse_tripped" -> FailReasonBanner(
                title = "云端中继节点触发保护熔断（4009）",
                body = "当前中继节点已暂停中继转发以保护账期流量，局域网直连与本机输入不受影响，请稍后再试。",
            )
            else -> null
        }
    }
}
