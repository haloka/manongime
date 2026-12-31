package link.socie.ime.p2p

import java.nio.charset.StandardCharsets
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Test
import uniffi.ime_ffi.FfiPairingQrVersionStatus

class NetProtocolV2UiTest {

    @Test
    fun pairingQrVersionPrecheckDispatchesAllFourStatusesWithClearUpgradeGuidance() {
        val ok = NetProtocolV2Ui.evaluatePairingQrVersion(FfiPairingQrVersionStatus.CompatibleV2)
        assertTrue(ok.allowed)
        assertEquals("", ok.title)
        assertEquals("", ok.message)

        val remoteOldV1 = NetProtocolV2Ui.evaluatePairingQrVersion(
            FfiPairingQrVersionStatus.RemoteTooOld(localPv = 2u, remotePv = 1u),
        )
        assertFalse(remoteOldV1.allowed)
        assertTrue(remoteOldV1.message.contains("电脑端协议版本过旧（v1）"))
        assertTrue(remoteOldV1.message.contains("请升级电脑端码农输入法至 v2"))

        val remoteOldUnknown = NetProtocolV2Ui.evaluatePairingQrVersion(
            FfiPairingQrVersionStatus.RemoteTooOld(localPv = 2u, remotePv = null),
        )
        assertFalse(remoteOldUnknown.allowed)
        assertTrue(remoteOldUnknown.message.contains("电脑端协议版本过旧（v1）"))
        assertTrue(remoteOldUnknown.message.contains("v2"))

        val localOld = NetProtocolV2Ui.evaluatePairingQrVersion(
            FfiPairingQrVersionStatus.LocalTooOld(localPv = 2u, remotePv = 3u),
        )
        assertFalse(localOld.allowed)
        assertTrue(localOld.message.contains("手机端协议版本过旧（v2）"))
        assertTrue(localOld.message.contains("请升级手机端至 v3"))

        val malformed = NetProtocolV2Ui.evaluatePairingQrVersion(
            FfiPairingQrVersionStatus.Malformed(reason = "unknown query key: secret_token=abc"),
        )
        assertFalse(malformed.allowed)
        assertTrue(malformed.title.contains("无效"))
        assertTrue(malformed.message.contains("格式无效"))
        // SAFE-001: never reflect raw untrusted reason tokens back into user-facing UI.
        assertFalse(malformed.message.contains("secret_token"))
    }

    @Test
    fun hubAndRelayErrorClassifierDisambiguates426AndStopsRetryOnTerminalCodes() {
        // 1. Authoritative HTTP 426 protocol_version_mismatch -> stop retrying.
        assertEquals(
            NetProtocolV2Ui.HubErrorKind.PROTOCOL_VERSION_MISMATCH,
            NetProtocolV2Ui.classifyHubOrRelayError("hub HTTP 426 (protocol_version_mismatch): upgrade required"),
        )
        val dlg426 = NetProtocolV2Ui.formatHubOrRelayErrorDialog(
            "relay HTTP upgrade rejected: 426 (protocol_version_mismatch)",
            localPv = 2,
        )
        assertTrue(dlg426.stopRetrying)
        assertTrue(dlg426.title.contains("426"))
        assertTrue(dlg426.message.contains("v2"))
        assertTrue(dlg426.message.contains("停止自动重试"))

        // 2. Proxy-stripped HTTP 426 upgrade_required -> NOT protocol mismatch, keep failover path.
        assertEquals(
            NetProtocolV2Ui.HubErrorKind.OTHER,
            NetProtocolV2Ui.classifyHubOrRelayError("relay HTTP upgrade rejected: 426 (upgrade_required)"),
        )
        assertFalse(
            NetProtocolV2Ui.formatHubOrRelayErrorDialog("relay HTTP upgrade rejected: 426 (upgrade_required)").stopRetrying,
        )

        // 3. WS Close 4004 -> protocol mismatch, stop retrying.
        assertEquals(
            NetProtocolV2Ui.HubErrorKind.PROTOCOL_VERSION_MISMATCH,
            NetProtocolV2Ui.classifyHubOrRelayError("relay closed (4004): protocol_version_mismatch"),
        )

        // 4. HTTP 429 daily_quota_exceeded & WS Close 4008 -> daily quota exceeded, stop retrying.
        assertEquals(
            NetProtocolV2Ui.HubErrorKind.DAILY_QUOTA_EXCEEDED,
            NetProtocolV2Ui.classifyHubOrRelayError("hub HTTP 429 (daily_quota_exceeded): quota reached"),
        )
        val dlg4008 = NetProtocolV2Ui.formatHubOrRelayErrorDialog("relay closed (4008): daily quota")
        assertTrue(dlg4008.stopRetrying)
        assertTrue(dlg4008.title.contains("4008"))

        // 5. HTTP 503 monthly_fuse_tripped / quota_table_full & WS Close 4009 -> monthly fuse, stop retrying.
        assertEquals(
            NetProtocolV2Ui.HubErrorKind.MONTHLY_FUSE_TRIPPED,
            NetProtocolV2Ui.classifyHubOrRelayError("hub HTTP 503 (monthly_fuse_tripped): fuse tripped"),
        )
        assertEquals(
            NetProtocolV2Ui.HubErrorKind.MONTHLY_FUSE_TRIPPED,
            NetProtocolV2Ui.classifyHubOrRelayError("hub HTTP 503 (quota_table_full): full"),
        )
        val dlg4009 = NetProtocolV2Ui.formatHubOrRelayErrorDialog("relay closed (4009): monthly fuse")
        assertTrue(dlg4009.stopRetrying)
        assertTrue(dlg4009.title.contains("4009"))

        // 6. Legacy v1 credentials Fail-Closed -> guide re-pairing.
        assertTrue(
            NetProtocolV2Ui.isLegacyCredentialsError(
                "invalid credentials json: unsupported credentials version 1 (expected 2; re-pairing required)",
            ),
        )
        assertTrue(
            NetProtocolV2Ui.isLegacyCredentialsError(
                "invalid credentials json: unsupported trusted peer protocol_version 1 (expected 2; re-pairing required)",
            ),
        )
        val dlgV1 = NetProtocolV2Ui.formatHubOrRelayErrorDialog(
            "invalid credentials json: unsupported credentials version 1 (expected 2; re-pairing required)",
        )
        assertTrue(dlgV1.stopRetrying)
        assertTrue(dlgV1.title.contains("v1"))
        assertTrue(dlgV1.message.contains("重新扫码配对"))
    }

    @Test
    fun mdnsTxtFilterSilentlyIgnoresLegacyAndForgedBroadcastsWithoutPoisoningValidPeer() {
        fun bytes(s: String): ByteArray = s.toByteArray(StandardCharsets.UTF_8)

        var matcherCalls = 0
        val fakeMatcher: (String?, String?, String) -> String? = { txtV, txtPv, tag16 ->
            matcherCalls += 1
            if (txtV == "3" && txtPv == "2" && tag16 == "0123456789abcdef") "peer-v2-id" else null
        }

        // Legacy v=2 broadcast (no pv) -> silently ignored, matcher never invoked.
        val legacyAttrs = mapOf("v" to bytes("2"), "tag16" to bytes("0123456789abcdef"))
        assertNull(MdnsPeerDiscovery.matchResolvedMdnsAttributes(legacyAttrs, fakeMatcher))
        assertEquals(0, matcherCalls)

        // Forged LAN DoS broadcast with pv=99 -> silently ignored, matcher never invoked.
        val forgedAttrs = mapOf(
            "v" to bytes("3"),
            "pv" to bytes("99"),
            "tag16" to bytes("0123456789abcdef"),
        )
        assertNull(MdnsPeerDiscovery.matchResolvedMdnsAttributes(forgedAttrs, fakeMatcher))
        assertEquals(0, matcherCalls)

        // Missing pv or missing tag16 -> silently ignored.
        assertNull(
            MdnsPeerDiscovery.matchResolvedMdnsAttributes(
                mapOf("v" to bytes("3"), "tag16" to bytes("0123456789abcdef")),
                fakeMatcher,
            ),
        )
        assertNull(
            MdnsPeerDiscovery.matchResolvedMdnsAttributes(
                mapOf("v" to bytes("3"), "pv" to bytes("2")),
                fakeMatcher,
            ),
        )
        assertEquals(0, matcherCalls)

        // Legitimate v=3, pv=2 broadcast right after forged broadcasts -> still matches cleanly.
        val validAttrs = mapOf(
            "v" to bytes("3"),
            "pv" to bytes("2"),
            "tag16" to bytes("0123456789abcdef"),
        )
        assertEquals("peer-v2-id", MdnsPeerDiscovery.matchResolvedMdnsAttributes(validAttrs, fakeMatcher))
        assertEquals(1, matcherCalls)

        // Case-insensitive DNS-SD TXT key extraction (RFC 6763).
        val upperAttrs = mapOf(
            "V" to bytes("3"),
            "PV" to bytes("2"),
            "TAG16" to bytes("0123456789abcdef"),
        )
        assertEquals("peer-v2-id", MdnsPeerDiscovery.matchResolvedMdnsAttributes(upperAttrs, fakeMatcher))
        assertEquals(2, matcherCalls)
    }

    @Test
    fun failReasonBannersAndRetrySuppressionCoverV2AndQuotaSlugs() {
        assertTrue(NetProtocolV2Ui.shouldSuppressAutoRetry("protocol_version_mismatch"))
        assertTrue(NetProtocolV2Ui.shouldSuppressAutoRetry("daily_quota_exceeded"))
        assertTrue(NetProtocolV2Ui.shouldSuppressAutoRetry("monthly_fuse_tripped"))
        assertFalse(NetProtocolV2Ui.shouldSuppressAutoRetry("peer_offline"))
        assertFalse(NetProtocolV2Ui.shouldSuppressAutoRetry(""))

        assertTrue(NetProtocolV2Ui.describeFailReasonShort("protocol_version_mismatch").contains("v2"))
        assertTrue(NetProtocolV2Ui.describeFailReasonShort("daily_quota_exceeded").contains("4008"))
        assertTrue(NetProtocolV2Ui.describeFailReasonShort("monthly_fuse_tripped").contains("4009"))

        val banner = NetProtocolV2Ui.describeFailReasonBanner("protocol_version_mismatch", localPv = 2)
        assertTrue(banner != null && banner.title.contains("426") && banner.body.contains("v2"))
        assertNull(NetProtocolV2Ui.describeFailReasonBanner("peer_offline", localPv = 2))

        assertEquals("v2", NetProtocolV2Ui.formatProtocolVersionBadge(2))
        assertEquals("协议 v2", NetProtocolV2Ui.formatProtocolHeaderBadge(2))
    }

    @Test
    fun credentialsRotationGuardProtectsFutureAndTransientBlobsWhileAllowingLegacyReset() {
        val v1BlobErr = "invalid credentials json: unsupported credentials version 1 (expected 2; re-pairing required)"
        val v1PeerErr = "invalid credentials json: unsupported trusted peer protocol_version 1 (expected 2; re-pairing required)"
        val v3BlobErr = "invalid credentials json: unsupported credentials version 3 (expected 2; re-pairing required)"
        val v3PeerErr = "invalid credentials json: unsupported trusted peer protocol_version 4 (expected 2; re-pairing required)"
        val transientErr = "invalid credentials json: unexpected EOF while parsing"

        // Strictly < v2 -> legacy, safe to rotate/reset.
        assertTrue(NetProtocolV2Ui.isLegacyCredentialsError(v1BlobErr, localPv = 2))
        assertTrue(NetProtocolV2Ui.isLegacyCredentialsError(v1PeerErr, localPv = 2))
        assertTrue(NetProtocolV2Ui.shouldRotateCredentialsOnError(v1BlobErr, localPv = 2))
        assertTrue(NetProtocolV2Ui.shouldRotateCredentialsOnError(v1PeerErr, localPv = 2))
        assertFalse(NetProtocolV2Ui.isFutureCredentialsError(v1BlobErr, localPv = 2))

        // Strictly > v2 -> future credentials, MUST NOT be rotated or wiped!
        assertFalse(NetProtocolV2Ui.isLegacyCredentialsError(v3BlobErr, localPv = 2))
        assertFalse(NetProtocolV2Ui.isLegacyCredentialsError(v3PeerErr, localPv = 2))
        assertFalse(NetProtocolV2Ui.shouldRotateCredentialsOnError(v3BlobErr, localPv = 2))
        assertFalse(NetProtocolV2Ui.shouldRotateCredentialsOnError(v3PeerErr, localPv = 2))
        assertTrue(NetProtocolV2Ui.isFutureCredentialsError(v3BlobErr, localPv = 2))
        assertTrue(NetProtocolV2Ui.isFutureCredentialsError(v3PeerErr, localPv = 2))

        val futureDlg = NetProtocolV2Ui.formatHubOrRelayErrorDialog(v3BlobErr, localPv = 2)
        assertTrue(futureDlg.stopRetrying)
        assertTrue(futureDlg.title.contains("v3"))
        assertTrue(futureDlg.message.contains("升级"))

        // Transient / unknown errors -> MUST NOT be rotated or wiped!
        assertFalse(NetProtocolV2Ui.isLegacyCredentialsError(transientErr, localPv = 2))
        assertFalse(NetProtocolV2Ui.isFutureCredentialsError(transientErr, localPv = 2))
        assertFalse(NetProtocolV2Ui.shouldRotateCredentialsOnError(transientErr, localPv = 2))
        assertFalse(NetProtocolV2Ui.shouldRotateCredentialsOnError(null, localPv = 2))
    }

    @Test
    fun topBarOfflineChipsRenderDedicatedLabelsForProtocolMismatchAndQuotaFuse() {
        val protoChip = NetProtocolV2Ui.topBarOfflineChipForFailReason("protocol_version_mismatch")
        assertTrue(protoChip != null && protoChip.text.contains("协议不匹配") && protoChip.compactText == "需升级")

        val quotaChip = NetProtocolV2Ui.topBarOfflineChipForFailReason("daily_quota_exceeded")
        assertTrue(quotaChip != null && quotaChip.text.contains("配额已满") && quotaChip.compactText == "配额已满")

        val fuseChip = NetProtocolV2Ui.topBarOfflineChipForFailReason("monthly_fuse_tripped")
        assertTrue(fuseChip != null && fuseChip.text.contains("中继熔断") && fuseChip.compactText == "中继熔断")

        assertNull(NetProtocolV2Ui.topBarOfflineChipForFailReason("peer_offline"))
        assertNull(NetProtocolV2Ui.topBarOfflineChipForFailReason(""))
        assertNull(NetProtocolV2Ui.topBarOfflineChipForFailReason(null))
    }
}
