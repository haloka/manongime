package link.socie.ime.p2p

import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertTrue
import org.junit.Test
import uniffi.ime_ffi.RunMode

class PeerChannelLabelsTest {

    @Test
    fun isDirectChannelAcceptsLanOverlayIpv6AndStun() {
        assertTrue(PeerChannelLabels.isDirectChannel(PeerChannelLabels.CHANNEL_LAN))
        assertTrue(PeerChannelLabels.isDirectChannel(PeerChannelLabels.CHANNEL_OVERLAY))
        assertTrue(PeerChannelLabels.isDirectChannel(PeerChannelLabels.CHANNEL_IPV6))
        assertTrue(PeerChannelLabels.isDirectChannel(PeerChannelLabels.CHANNEL_STUN))
        assertTrue(PeerChannelLabels.isDirectChannel("LAN"))
        assertTrue(PeerChannelLabels.isDirectChannel("OVERLAY"))
        assertTrue(PeerChannelLabels.isDirectChannel("IPv6"))
        assertTrue(PeerChannelLabels.isDirectChannel("STUN"))
    }

    @Test
    fun isDirectChannelRejectsRelayNullEmptyCaseMismatchesAndUnknown() {
        assertFalse(PeerChannelLabels.isDirectChannel(PeerChannelLabels.CHANNEL_RELAY))
        assertFalse(PeerChannelLabels.isDirectChannel(PeerChannelLabels.CHANNEL_UDP_RELAY))
        assertFalse(PeerChannelLabels.isDirectChannel("RELAY"))
        assertFalse(PeerChannelLabels.isDirectChannel("UDP_RELAY"))
        assertFalse(PeerChannelLabels.isDirectChannel("udp_relay"))
        assertFalse(PeerChannelLabels.isDirectChannel(null))
        assertFalse(PeerChannelLabels.isDirectChannel(""))
        assertFalse(PeerChannelLabels.isDirectChannel("   "))
        assertFalse(PeerChannelLabels.isDirectChannel("lan"))
        assertFalse(PeerChannelLabels.isDirectChannel("Lan"))
        assertFalse(PeerChannelLabels.isDirectChannel("ipv6"))
        assertFalse(PeerChannelLabels.isDirectChannel("IPV6"))
        assertFalse(PeerChannelLabels.isDirectChannel("stun"))
        assertFalse(PeerChannelLabels.isDirectChannel("relay"))
        assertFalse(PeerChannelLabels.isDirectChannel("LAN "))
        assertFalse(PeerChannelLabels.isDirectChannel(" LAN"))
        assertFalse(PeerChannelLabels.isDirectChannel("DIRECT"))
        assertFalse(PeerChannelLabels.isDirectChannel("QUIC"))
        assertFalse(PeerChannelLabels.isDirectChannel("UNKNOWN"))
    }

    @Test
    fun isRelayMatchesExactRelayAndUdpRelayConstants() {
        assertTrue(PeerChannelLabels.isRelay(PeerChannelLabels.CHANNEL_RELAY))
        assertTrue(PeerChannelLabels.isRelay(PeerChannelLabels.CHANNEL_UDP_RELAY))
        assertFalse(PeerChannelLabels.isRelay("relay"))
        assertFalse(PeerChannelLabels.isRelay("udp_relay"))
        assertFalse(PeerChannelLabels.isRelay(PeerChannelLabels.CHANNEL_LAN))
        assertFalse(PeerChannelLabels.isRelay(PeerChannelLabels.CHANNEL_OVERLAY))
        assertFalse(PeerChannelLabels.isRelay(null))
    }

    @Test
    fun topBarPrefixAndChannelChangeClearLatencies() {
        assertEquals("PC 协同", PeerChannelLabels.topBarPrefix(RunMode.SMART_COLLABORATIVE, "DevPC", "LAN"))
        assertEquals("PC 协同", PeerChannelLabels.topBarPrefix(RunMode.SMART_COLLABORATIVE, "DevPC", "OVERLAY"))
        assertEquals("PC 中继", PeerChannelLabels.topBarPrefix(RunMode.SMART_COLLABORATIVE, "DevPC", "UDP_RELAY"))
        assertEquals("PC 中继", PeerChannelLabels.topBarPrefix(RunMode.SMART_COLLABORATIVE, "DevPC", "RELAY"))
        assertEquals("⚡DevPC", PeerChannelLabels.topBarPrefix(RunMode.PC_GEEK, "DevPC", "IPv6"))
        assertEquals("⚡DevPC", PeerChannelLabels.topBarPrefix(RunMode.PC_GEEK, "DevPC", "OVERLAY"))
        assertEquals("⚡DevPC中继", PeerChannelLabels.topBarPrefix(RunMode.PC_GEEK, "DevPC", "UDP_RELAY"))
        assertEquals("⚡DevPC中继", PeerChannelLabels.topBarPrefix(RunMode.PC_GEEK, "DevPC", "RELAY"))
        assertEquals("Overlay 直连", PeerChannelLabels.settingsChannelBadge("OVERLAY"))
        assertEquals("UDP 密文中继", PeerChannelLabels.settingsChannelBadge("UDP_RELAY"))
        assertEquals("Tier-1.5 Overlay", PeerChannelLabels.settingsChannelTierLabel("OVERLAY"))
        assertEquals("Tier-1 LAN", PeerChannelLabels.settingsChannelTierLabel("LAN"))
        assertEquals("Tier-3.5 UDP", PeerChannelLabels.settingsChannelTierLabel("UDP_RELAY"))
        assertEquals("Tier-4 WSS", PeerChannelLabels.settingsChannelTierLabel("RELAY"))
        assertTrue(PeerChannelLabels.shouldClearLatenciesOnChannelChange("LAN", "OVERLAY"))
        assertTrue(PeerChannelLabels.shouldClearLatenciesOnChannelChange("UDP_RELAY", "RELAY"))
        assertTrue(PeerChannelLabels.shouldClearLatenciesOnChannelChange("LAN", "RELAY"))
        assertFalse(PeerChannelLabels.shouldClearLatenciesOnChannelChange("LAN", "LAN"))
    }

    @Test
    fun detectsInPlaceSecondaryPromotionChannelOrPeerChange() {
        assertTrue(
            PeerChannelLabels.hasActivePeerChannelOrIdentityChanged(
                previousDeviceIdHex = "peer-1",
                previousChannel = PeerChannelLabels.CHANNEL_LAN,
                nextDeviceIdHex = "peer-1",
                nextChannel = PeerChannelLabels.CHANNEL_UDP_RELAY,
            ),
        )
        assertTrue(
            PeerChannelLabels.hasActivePeerChannelOrIdentityChanged(
                previousDeviceIdHex = "peer-1",
                previousChannel = PeerChannelLabels.CHANNEL_STUN,
                nextDeviceIdHex = "peer-1",
                nextChannel = PeerChannelLabels.CHANNEL_UDP_RELAY,
            ),
        )
        assertTrue(
            PeerChannelLabels.hasActivePeerChannelOrIdentityChanged(
                previousDeviceIdHex = "peer-1",
                previousChannel = PeerChannelLabels.CHANNEL_LAN,
                nextDeviceIdHex = "peer-2",
                nextChannel = PeerChannelLabels.CHANNEL_LAN,
            ),
        )
        assertFalse(
            PeerChannelLabels.hasActivePeerChannelOrIdentityChanged(
                previousDeviceIdHex = "peer-1",
                previousChannel = PeerChannelLabels.CHANNEL_LAN,
                nextDeviceIdHex = "peer-1",
                nextChannel = PeerChannelLabels.CHANNEL_LAN,
            ),
        )
    }
}
