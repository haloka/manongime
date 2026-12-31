package link.socie.ime.p2p

import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertTrue
import org.junit.Test
import uniffi.ime_ffi.InputFieldClass

class Wave4MultiNicAndIdleCutoffTest {

    private class FakeScheduler : PeerLinkStateCoordinator.RetryScheduler {
        private data class Task(val runAtMs: Long, val runnable: Runnable)

        var nowMs: Long = 0L
            private set
        private val tasks = ArrayList<Task>()

        override fun postDelayed(delayMs: Long, runnable: Runnable) {
            tasks.add(Task(nowMs + delayMs, runnable))
        }

        override fun removeCallbacks(runnable: Runnable) {
            tasks.removeAll { it.runnable === runnable }
        }

        fun advanceBy(deltaMs: Long) {
            nowMs += deltaMs
            while (true) {
                val due = tasks.filter { it.runAtMs <= nowMs }.minByOrNull { it.runAtMs } ?: break
                tasks.remove(due)
                due.runnable.run()
            }
        }
    }

    private class FakeIdleHooks : P2pIdleCutoffCoordinator.Hooks {
        var inputViewVisible = false
        var crdtSyncInFlight = false
        var activePeer = true
        var tickWillClose = true

        val events = ArrayList<String>()
        var closedCount = 0

        override fun isInputViewVisible(): Boolean = inputViewVisible
        override fun isCrdtSyncInFlight(): Boolean = crdtSyncInFlight
        override fun hasActivePeer(): Boolean = activePeer

        override fun notifyRustKeyboardShown(inputClass: InputFieldClass) {
            events += "shown:$inputClass"
        }

        override fun notifyRustKeyboardHidden() {
            events += "hidden"
        }

        override fun tickRustIdleCutoff(onResult: (closed: Boolean) -> Unit) {
            events += "tick:$tickWillClose"
            onResult(tickWillClose)
        }

        override fun onIdleCutoffClosed() {
            activePeer = false
            closedCount += 1
            events += "closed"
        }
    }

    @Test
    fun interfaceCollectorPreservesStrictTransportVpnFlagAndStripsZoneIds() {
        val raw = listOf(
            // Cellular CGNAT interface (100.64.0.0/10) WITHOUT TRANSPORT_VPN MUST stay isVpnOrTun=false.
            LocalNetworkInterfaceCollector.RawNetworkSnapshot(
                interfaceName = "rmnet_data0",
                hasVpnTransport = false,
                hostAddresses = listOf("100.64.12.34", "fe80::1%rmnet_data0"),
            ),
            // Tailscale/WireGuard VPN tunnel WITH TRANSPORT_VPN -> isVpnOrTun=true.
            LocalNetworkInterfaceCollector.RawNetworkSnapshot(
                interfaceName = "tun0",
                hasVpnTransport = true,
                hostAddresses = listOf("100.96.5.6", "fd7a:115c:a1e0::1%tun0", "100.96.5.6"),
            ),
            // Wi-Fi physical NIC.
            LocalNetworkInterfaceCollector.RawNetworkSnapshot(
                interfaceName = "wlan0",
                hasVpnTransport = false,
                hostAddresses = listOf("192.168.1.42", " "),
            ),
            // Empty-address interface dropped cleanly.
            LocalNetworkInterfaceCollector.RawNetworkSnapshot(
                interfaceName = "dummy0",
                hasVpnTransport = false,
                hostAddresses = emptyList(),
            ),
        )

        val ffi = LocalNetworkInterfaceCollector.toFfiInterfaces(raw)
        assertEquals(3, ffi.size)

        val cell = ffi.first { it.name == "rmnet_data0" }
        assertFalse(cell.isVpnOrTun)
        assertEquals(listOf("100.64.12.34", "fe80::1"), cell.ipAddrs)

        val tun = ffi.first { it.name == "tun0" }
        assertTrue(tun.isVpnOrTun)
        assertEquals(listOf("100.96.5.6", "fd7a:115c:a1e0::1"), tun.ipAddrs)

        val wifi = ffi.first { it.name == "wlan0" }
        assertFalse(wifi.isVpnOrTun)
        assertEquals(listOf("192.168.1.42"), wifi.ipAddrs)
    }

    @Test
    fun idleCutoffClosesConnectionAt15sWhenHiddenAndDefersDuringInFlightCrdtSync() {
        val scheduler = FakeScheduler()
        val hooks = FakeIdleHooks()
        val coord = P2pIdleCutoffCoordinator(scheduler, hooks)

        // Keyboard hidden while CRDT sync is in flight -> defer cutoff until sync completes.
        hooks.inputViewVisible = false
        hooks.crdtSyncInFlight = true
        coord.onKeyboardHidden()
        assertTrue(coord.hasPendingCheck)
        assertEquals(listOf("hidden"), hooks.events)

        scheduler.advanceBy(P2pIdleCutoffCoordinator.IDLE_CUTOFF_DELAY_MS)
        assertEquals(0, hooks.closedCount)
        assertTrue(coord.hasPendingCheck)

        // CRDT sync finishes -> next poll triggers tickRustIdleCutoff and closes cleanly.
        hooks.crdtSyncInFlight = false
        scheduler.advanceBy(P2pIdleCutoffCoordinator.CRDT_DEFER_POLL_MS)
        assertEquals(1, hooks.closedCount)
        assertFalse(hooks.activePeer)
        assertFalse(coord.hasPendingCheck)
        assertEquals(listOf("hidden", "tick:true", "closed"), hooks.events)
    }

    @Test
    fun keyboardShownBefore15sCancelsIdleCutoffAndRestoresActiveLifecycle() {
        val scheduler = FakeScheduler()
        val hooks = FakeIdleHooks()
        val coord = P2pIdleCutoffCoordinator(scheduler, hooks)

        hooks.inputViewVisible = false
        coord.onKeyboardHidden()
        scheduler.advanceBy(10_000L)
        assertEquals(0, hooks.closedCount)

        hooks.inputViewVisible = true
        coord.onKeyboardShown(InputFieldClass.NORMAL)
        assertFalse(coord.hasPendingCheck)

        // Advancing well past 15s never fires the cancelled cutoff.
        scheduler.advanceBy(20_000L)
        assertEquals(0, hooks.closedCount)
        assertEquals(listOf("hidden", "shown:NORMAL"), hooks.events)
    }

    @Test
    fun idleCutoffRetriesOnceIfRustElapsedClockLagsBehindMainHandler() {
        val scheduler = FakeScheduler()
        val hooks = FakeIdleHooks().apply {
            tickWillClose = false
        }
        val coord = P2pIdleCutoffCoordinator(scheduler, hooks)

        coord.onKeyboardHidden()
        scheduler.advanceBy(P2pIdleCutoffCoordinator.IDLE_CUTOFF_DELAY_MS)
        assertEquals(0, hooks.closedCount)
        assertTrue(coord.hasPendingCheck)

        hooks.tickWillClose = true
        scheduler.advanceBy(P2pIdleCutoffCoordinator.LATE_RETRY_DELAY_MS)
        assertEquals(1, hooks.closedCount)
        assertFalse(coord.hasPendingCheck)
    }
}
