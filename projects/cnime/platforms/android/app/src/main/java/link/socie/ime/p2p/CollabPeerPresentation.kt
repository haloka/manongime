package link.socie.ime.p2p

/**
 * Pure presentation & lifecycle copy rules for the Android Collaboration tab.
 *
 * Keeps compute-host vs same-account input-device role layering, reconnect button
 * gating, local-vs-cloud removal copy, and `cnime://hub-linked` deep-link matching
 * deterministic and JVM unit-testable.
 */
object CollabPeerPresentation {

    data class PeerItemModel(
        val deviceIdHex: String,
        val deviceName: String,
        val platform: String,
        val fingerprintShort: String,
        val canServeCompute: Boolean,
        val hubOnly: Boolean,
    )

    data class PartitionedPeers(
        val computeHosts: List<PeerItemModel>,
        val otherInputDevices: List<PeerItemModel>,
    )

    data class RemovePeerDialogCopy(
        val title: String,
        val message: String,
        val confirmLabel: String,
        val showManageCloudButton: Boolean,
    )

    data class UnlinkHubDialogCopy(
        val title: String,
        val message: String,
        val confirmLabel: String,
    )

    fun partitionByRole(peers: List<PeerItemModel>): PartitionedPeers {
        val computeHosts = ArrayList<PeerItemModel>(peers.size)
        val otherInputDevices = ArrayList<PeerItemModel>()
        for (peer in peers) {
            if (peer.canServeCompute) {
                computeHosts.add(peer)
            } else {
                otherInputDevices.add(peer)
            }
        }
        return PartitionedPeers(
            computeHosts = computeHosts,
            otherInputDevices = otherInputDevices,
        )
    }

    /**
     * Only compute hosts (`canServeCompute == true`) may render the「立即重连」primary action,
     * and only while collaboration mode is active and the peer is not currently connected.
     */
    fun shouldShowReconnectButton(
        peer: PeerItemModel,
        localOnly: Boolean,
        isLive: Boolean,
    ): Boolean = peer.canServeCompute && !localOnly && !isLive

    fun peerRoleBadgeText(peer: PeerItemModel): String = if (peer.canServeCompute) {
        if (peer.hubOnly) "${peer.platform} · 云端算力" else "${peer.platform} · 算力电脑"
    } else {
        "${peer.platform} · 同账号输入端"
    }

    fun removeActionButtonLabel(peer: PeerItemModel): String =
        if (peer.hubOnly) "本机停用" else "移除本地配对"

    fun removePeerDialogCopy(
        peer: PeerItemModel,
        hubLinked: Boolean,
    ): RemovePeerDialogCopy = if (!peer.hubOnly) {
        val msg = if (hubLinked) {
            "确定移除本机与「${peer.deviceName}」的本地配对信任吗？\n\n" +
                "本操作会撤销本机对该设备的局域网直连信任，且后续目录同步不会自动恢复；" +
                "若该设备仍绑定在 imehub 云账号下，请前往 imehub 网页控制台彻底移除云端设备。"
        } else {
            "确定移除本机与「${peer.deviceName}」的本地配对信任吗？\n\n" +
                "移除后该设备将无法继续连接本机，如需恢复请重新扫码配对。"
        }
        RemovePeerDialogCopy(
            title = "移除本地配对",
            message = msg,
            confirmLabel = "移除本地配对",
            showManageCloudButton = hubLinked,
        )
    } else {
        RemovePeerDialogCopy(
            title = "停用云端同步设备",
            message = "「${peer.deviceName}」来自 imehub 云账号设备目录。\n\n" +
                "• 仅在本机停用：撤销本机对该设备的信任（刷新目录不会复活）；\n" +
                "• 管理云账号设备：前往 imehub 网页控制台移除，可同步撤销全账号下所有设备对该设备的信任。",
            confirmLabel = "仅在本机停用",
            showManageCloudButton = true,
        )
    }

    fun unlinkHubDialogCopy(hasLocalQrPeers: Boolean): UnlinkHubDialogCopy = UnlinkHubDialogCopy(
        title = "解绑 imehub 云账号",
        message = if (hasLocalQrPeers) {
            "解绑后将停用本机的跨网云账号协同（IPv6 / 打洞 / 密文中继），并清除仅由云端同步的设备条目；\n\n" +
                "已通过扫码建立的局域网本地配对会继续保留，仍可在同一局域网内直连。"
        } else {
            "解绑后将停用本机的跨网云账号协同（IPv6 / 打洞 / 密文中继），并清除仅由云端同步的设备条目。确定解绑吗？"
        },
        confirmLabel = "确认解绑",
    )

    fun isHubLinkedReturnUri(scheme: String?, host: String?): Boolean =
        scheme.equals("cnime", ignoreCase = true) && host.equals("hub-linked", ignoreCase = true)

    /**
     * Compares two device ID strings regardless of UUID hyphen formatting or hex case
     * (`ActivePeerInfoFfi.deviceIdHex` uses hyphenated UUID while `TrustedPeerSummary.deviceIdHex`
     * uses 32-char lowercase hex).
     */
    fun deviceIdsMatch(a: String?, b: String?): Boolean {
        val na = a?.trim()?.replace("-", "") ?: return false
        val nb = b?.trim()?.replace("-", "") ?: return false
        return na.isNotEmpty() && na.equals(nb, ignoreCase = true)
    }
}
