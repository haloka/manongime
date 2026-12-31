package link.socie.ime.p2p

import uniffi.ime_ffi.RunMode

/**
 * Pure presentation helpers for P2P transport channel labels (`LAN`, `OVERLAY`, `IPv6`, `STUN`,
 * `UDP_RELAY`, `RELAY`) shared between the keyboard top bar and [link.socie.ime.SettingsActivity].
 */
object PeerChannelLabels {
    const val CHANNEL_LAN = "LAN"
    const val CHANNEL_OVERLAY = "OVERLAY"
    const val CHANNEL_IPV6 = "IPv6"
    const val CHANNEL_STUN = "STUN"
    const val CHANNEL_UDP_RELAY = "UDP_RELAY"
    const val CHANNEL_RELAY = "RELAY"

    fun isRelay(channel: String?): Boolean =
        channel == CHANNEL_RELAY || channel == CHANNEL_UDP_RELAY

    fun isDirectChannel(channel: String?): Boolean =
        channel == CHANNEL_LAN ||
            channel == CHANNEL_OVERLAY ||
            channel == CHANNEL_IPV6 ||
            channel == CHANNEL_STUN

    fun shortPeerName(name: String?): String {
        val trimmed = name?.trim().orEmpty()
        if (trimmed.isEmpty()) return "PC"
        return if (trimmed.length <= 10) trimmed else trimmed.take(9) + "…"
    }

    /**
     * TopBar link status prefix:
     * - [RunMode.PC_GEEK]: `⚡<shortName>中继` / `⚡PC中继` on `RELAY`, otherwise `⚡<shortName>` / `⚡PC`.
     * - Other collaborative modes: `PC 中继` on `RELAY`, otherwise `PC 协同`.
     */
    fun topBarPrefix(runMode: RunMode, deviceName: String?, channel: String?): String {
        val relay = isRelay(channel)
        return if (runMode == RunMode.PC_GEEK) {
            val base = if (!deviceName.isNullOrBlank()) "⚡${shortPeerName(deviceName)}" else "⚡PC"
            if (relay) "${base}中继" else base
        } else {
            if (relay) "PC 中继" else "PC 协同"
        }
    }

    /**
     * Settings paired-peer status badge label for an active transport channel.
     */
    fun settingsChannelBadge(channel: String?): String = when (channel) {
        CHANNEL_LAN -> "局域网"
        CHANNEL_OVERLAY -> "Overlay 直连"
        CHANNEL_IPV6 -> "IPv6 直连"
        CHANNEL_STUN -> "打洞"
        CHANNEL_UDP_RELAY -> "UDP 密文中继"
        CHANNEL_RELAY -> "中继"
        else -> "打洞"
    }

    /**
     * Settings paired-peer metric tier label for an active transport channel.
     */
    fun settingsChannelTierLabel(channel: String?): String = when (channel) {
        CHANNEL_LAN -> "Tier-1 LAN"
        CHANNEL_OVERLAY -> "Tier-1.5 Overlay"
        CHANNEL_IPV6 -> "Tier-2 IPv6"
        CHANNEL_STUN -> "Tier-3 STUN"
        CHANNEL_UDP_RELAY -> "Tier-3.5 UDP"
        CHANNEL_RELAY -> "Tier-4 WSS"
        else -> channel?.ifEmpty { "QUIC" } ?: "QUIC"
    }

    /**
     * Clears cached RTT latency samples whenever the active channel changes (including connecting,
     * disconnecting, or switching between direct LAN and encrypted RELAY) so old 10 ms LAN medians
     * never pollute a newly established RELAY session.
     */
    fun shouldClearLatenciesOnChannelChange(previousChannel: String?, nextChannel: String?): Boolean =
        previousChannel != nextChannel

    /**
     * Returns `true` when an in-place leg promotion (such as `ActiveActiveDuplicate` 0 ms failover
     * from `LAN`/`STUN` to `UDP_RELAY`) changed the live peer's channel or device identity while
     * keeping the session alive.
     */
    fun hasActivePeerChannelOrIdentityChanged(
        previousDeviceIdHex: String?,
        previousChannel: String?,
        nextDeviceIdHex: String?,
        nextChannel: String?,
    ): Boolean =
        previousDeviceIdHex != nextDeviceIdHex || previousChannel != nextChannel
}
