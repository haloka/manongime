package link.socie.ime.p2p

import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertTrue
import org.junit.Test
import uniffi.ime_ffi.RunMode

class PeerChannelLabelsTest {

    @Test
    fun isDirectChannelAcceptsOnlyLanIpv6AndStun() {
        assertTrue(PeerChannelLabels.isDirectChannel(PeerChannelLabels.CHANNEL_LAN))
        assertTrue(PeerChannelLabels.isDirectChannel(PeerChannelLabels.CHANNEL_IPV6))
        assertTrue(PeerChannelLabels.isDirectChannel(PeerChannelLabels.CHANNEL_STUN))
        assertTrue(PeerChannelLabels.isDirectChannel("LAN"))
        assertTrue(PeerChannelLabels.isDirectChannel("IPv6"))
        assertTrue(PeerChannelLabels.isDirectChannel("STUN"))
    }

    @Test
    fun isDirectChannelRejectsRelayNullEmptyCaseMismatchesAndUnknown() {
        assertFalse(PeerChannelLabels.isDirectChannel(PeerChannelLabels.CHANNEL_RELAY))
        assertFalse(PeerChannelLabels.isDirectChannel("RELAY"))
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
    fun isRelayMatchesOnlyExactRelayConstant() {
        assertTrue(PeerChannelLabels.isRelay(PeerChannelLabels.CHANNEL_RELAY))
        assertFalse(PeerChannelLabels.isRelay("relay"))
        assertFalse(PeerChannelLabels.isRelay(PeerChannelLabels.CHANNEL_LAN))
        assertFalse(PeerChannelLabels.isRelay(null))
    }

    @Test
    fun topBarPrefixAndChannelChangeClearLatencies() {
        assertEquals("PC 协同", PeerChannelLabels.topBarPrefix(RunMode.SMART_COLLABORATIVE, "DevPC", "LAN"))
        assertEquals("PC 中继", PeerChannelLabels.topBarPrefix(RunMode.SMART_COLLABORATIVE, "DevPC", "RELAY"))
        assertEquals("⚡DevPC", PeerChannelLabels.topBarPrefix(RunMode.PC_GEEK, "DevPC", "IPv6"))
        assertEquals("⚡DevPC中继", PeerChannelLabels.topBarPrefix(RunMode.PC_GEEK, "DevPC", "RELAY"))
        assertTrue(PeerChannelLabels.shouldClearLatenciesOnChannelChange("LAN", "RELAY"))
        assertFalse(PeerChannelLabels.shouldClearLatenciesOnChannelChange("LAN", "LAN"))
    }
}
