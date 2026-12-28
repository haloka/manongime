package link.socie.ime.p2p

import uniffi.ime_ffi.RunMode

/**
 * Pure presentation helpers for P2P transport channel labels (`LAN`, `IPv6`, `STUN`, `RELAY`)
 * shared between the keyboard top bar and [link.socie.ime.SettingsActivity].
 */
object PeerChannelLabels {
    const val CHANNEL_LAN = "LAN"
    const val CHANNEL_IPV6 = "IPv6"
    const val CHANNEL_STUN = "STUN"
    const val CHANNEL_RELAY = "RELAY"

    fun isRelay(channel: String?): Boolean = channel == CHANNEL_RELAY

    fun isDirectChannel(channel: String?): Boolean =
        channel == CHANNEL_LAN || channel == CHANNEL_IPV6 || channel == CHANNEL_STUN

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
        CHANNEL_IPV6 -> "IPv6 直连"
        CHANNEL_STUN -> "打洞"
        CHANNEL_RELAY -> "中继"
        else -> "打洞"
    }

    /**
     * Clears cached RTT latency samples whenever the active channel changes (including connecting,
     * disconnecting, or switching between direct LAN and encrypted RELAY) so old 10 ms LAN medians
     * never pollute a newly established RELAY session.
     */
    fun shouldClearLatenciesOnChannelChange(previousChannel: String?, nextChannel: String?): Boolean =
        previousChannel != nextChannel
}
