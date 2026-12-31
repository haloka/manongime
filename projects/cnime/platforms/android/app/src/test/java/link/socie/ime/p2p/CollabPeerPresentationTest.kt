package link.socie.ime.p2p

import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertTrue
import org.junit.Test

class CollabPeerPresentationTest {

    private val localPc = CollabPeerPresentation.PeerItemModel(
        deviceIdHex = "018f0000-0000-7000-8000-000000000001",
        deviceName = "Desktop-PC",
        platform = "Windows",
        fingerprintShort = "aaaa1111",
        canServeCompute = true,
        hubOnly = false,
    )

    private val cloudMac = CollabPeerPresentation.PeerItemModel(
        deviceIdHex = "018f0000-0000-7000-8000-000000000002",
        deviceName = "Studio-Mac",
        platform = "macOS",
        fingerprintShort = "bbbb2222",
        canServeCompute = true,
        hubOnly = true,
    )

    private val siblingPhone = CollabPeerPresentation.PeerItemModel(
        deviceIdHex = "018f0000-0000-7000-8000-000000000003",
        deviceName = "Backup-Phone",
        platform = "Android",
        fingerprintShort = "cccc3333",
        canServeCompute = false,
        hubOnly = true,
    )

    @Test
    fun partitionByRoleSeparatesComputeHostsFromSameAccountInputDevices() {
        val part = CollabPeerPresentation.partitionByRole(listOf(localPc, siblingPhone, cloudMac))
        assertEquals(listOf(localPc, cloudMac), part.computeHosts)
        assertEquals(listOf(siblingPhone), part.otherInputDevices)
    }

    @Test
    fun reconnectButtonShownOnlyForDisconnectedComputeHostsInCollabMode() {
        assertTrue(CollabPeerPresentation.shouldShowReconnectButton(localPc, localOnly = false, isLive = false))
        assertTrue(CollabPeerPresentation.shouldShowReconnectButton(cloudMac, localOnly = false, isLive = false))
        assertFalse(CollabPeerPresentation.shouldShowReconnectButton(localPc, localOnly = false, isLive = true))
        assertFalse(CollabPeerPresentation.shouldShowReconnectButton(localPc, localOnly = true, isLive = false))
        // Non-compute input devices MUST NEVER show misleading「立即重连」button.
        assertFalse(CollabPeerPresentation.shouldShowReconnectButton(siblingPhone, localOnly = false, isLive = false))
        assertFalse(CollabPeerPresentation.shouldShowReconnectButton(siblingPhone, localOnly = false, isLive = true))
    }

    @Test
    fun removalAndUnlinkCopyDistinguishesLocalPairingFromCloudAccountManagement() {
        assertEquals("移除本地配对", CollabPeerPresentation.removeActionButtonLabel(localPc))
        assertEquals("本机停用", CollabPeerPresentation.removeActionButtonLabel(cloudMac))
        assertEquals("本机停用", CollabPeerPresentation.removeActionButtonLabel(siblingPhone))

        val localNoHub = CollabPeerPresentation.removePeerDialogCopy(localPc, hubLinked = false)
        assertEquals("移除本地配对", localNoHub.title)
        assertFalse(localNoHub.showManageCloudButton)
        assertTrue(localNoHub.message.contains("本地配对"))

        val localWithHub = CollabPeerPresentation.removePeerDialogCopy(localPc, hubLinked = true)
        assertTrue(localWithHub.showManageCloudButton)
        assertTrue(localWithHub.message.contains("imehub"))

        val cloudPeerCopy = CollabPeerPresentation.removePeerDialogCopy(cloudMac, hubLinked = true)
        assertEquals("停用云端同步设备", cloudPeerCopy.title)
        assertTrue(cloudPeerCopy.showManageCloudButton)
        assertTrue(cloudPeerCopy.message.contains("不会复活"))
        assertTrue(cloudPeerCopy.message.contains("网页控制台"))

        val unlinkKeepLan = CollabPeerPresentation.unlinkHubDialogCopy(hasLocalQrPeers = true)
        assertTrue(unlinkKeepLan.message.contains("局域网本地配对会继续保留"))
        val unlinkNoLan = CollabPeerPresentation.unlinkHubDialogCopy(hasLocalQrPeers = false)
        assertFalse(unlinkNoLan.message.contains("会继续保留"))
    }

    @Test
    fun hubLinkedReturnDeepLinkMatchesExactSchemeAndHostOnly() {
        assertTrue(CollabPeerPresentation.isHubLinkedReturnUri("cnime", "hub-linked"))
        assertTrue(CollabPeerPresentation.isHubLinkedReturnUri("CNIME", "HUB-LINKED"))
        assertFalse(CollabPeerPresentation.isHubLinkedReturnUri("cnime", "pair"))
        assertFalse(CollabPeerPresentation.isHubLinkedReturnUri("https", "hub-linked"))
        assertFalse(CollabPeerPresentation.isHubLinkedReturnUri(null, null))
    }

    @Test
    fun deviceIdsMatchNormalizesHyphenatedUuidAndRawHex() {
        assertTrue(
            CollabPeerPresentation.deviceIdsMatch(
                "018f0000-0000-7000-8000-000000000001",
                "018F0000000070008000000000000001",
            ),
        )
        assertTrue(
            CollabPeerPresentation.deviceIdsMatch(
                "018f0000000070008000000000000001",
                "018f0000000070008000000000000001",
            ),
        )
        assertFalse(
            CollabPeerPresentation.deviceIdsMatch(
                "018f0000-0000-7000-8000-000000000001",
                "018f0000000070008000000000000002",
            ),
        )
        assertFalse(CollabPeerPresentation.deviceIdsMatch("", ""))
        assertFalse(CollabPeerPresentation.deviceIdsMatch(null, "018f0000000070008000000000000001"))
    }
}
