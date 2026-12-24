package link.socie.ime.p2p

import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertTrue
import org.junit.Test
import uniffi.ime_ffi.RunMode

class NetworkReconnectAndChannelLabelsTest {

    private class FakeDebounceScheduler : NetworkReconnectCoordinator.DebounceScheduler {
        private data class Scheduled(val runAtMs: Long, val runnable: Runnable)

        private var nowMs: Long = 0L
        private val queue = ArrayList<Scheduled>()

        override fun postDelayed(delayMs: Long, runnable: Runnable) {
            queue.add(Scheduled(nowMs + delayMs, runnable))
        }

        override fun removeCallbacks(runnable: Runnable) {
            queue.removeAll { it.runnable === runnable }
        }

        fun pendingCount(): Int = queue.size

        fun advanceBy(deltaMs: Long) {
            nowMs += deltaMs
            while (true) {
                val next = queue.filter { it.runAtMs <= nowMs }.minByOrNull { it.runAtMs } ?: break
                queue.remove(next)
                next.runnable.run()
            }
        }
    }

    private class FakeHooks : NetworkReconnectCoordinator.Hooks {
        var inputViewVisible: Boolean = true
        var sensitiveInput: Boolean = false
        var localOnlyMode: Boolean = false
        var configuredPeer: Boolean = true
        var epoch: ULong = 1uL

        /** When true, `runNotifyNetworkChangedAsync` queues completion callbacks for manual flushing. */
        var deferAsyncNotify: Boolean = false
        private val pendingAsyncCompletions = ArrayDeque<(Boolean) -> Unit>()

        val latencies = ArrayDeque<Long>()
        var activePeerChannel: String? = "LAN"

        var cancelP2pWakeupCalls: Int = 0
        var clearLatencyCalls: Int = 0
        var clearActivePeerCalls: Int = 0
        var refreshTopBarCalls: Int = 0
        var notifyNetworkChangedCalls: Int = 0
        var triggerWakeupCalls: Int = 0
        val events = ArrayList<String>()

        override fun isInputViewVisible(): Boolean = inputViewVisible
        override fun isSensitiveInput(): Boolean = sensitiveInput
        override fun isLocalOnlyMode(): Boolean = localOnlyMode
        override fun hasConfiguredPeer(): Boolean = configuredPeer
        override fun currentEpoch(): ULong = epoch

        override fun cancelP2pWakeupSync() {
            cancelP2pWakeupCalls += 1
            events += "cancelP2pWakeupSync"
        }

        override fun clearLatencySamples() {
            clearLatencyCalls += 1
            latencies.clear()
            events += "clearLatencySamples"
        }

        override fun clearActivePeer() {
            clearActivePeerCalls += 1
            activePeerChannel = null
            events += "clearActivePeer"
        }

        override fun refreshTopBar() {
            refreshTopBarCalls += 1
            events += "refreshTopBar"
        }

        override fun runNotifyNetworkChangedAsync(onDoneOnMain: (executed: Boolean) -> Unit) {
            notifyNetworkChangedCalls += 1
            events += "notifyNetworkChanged"
            if (deferAsyncNotify) {
                pendingAsyncCompletions.addLast(onDoneOnMain)
            } else {
                val executed = !sensitiveInput && !localOnlyMode
                onDoneOnMain(executed)
            }
        }

        override fun triggerLazyPeerWakeup() {
            triggerWakeupCalls += 1
            events += "triggerLazyPeerWakeup"
        }

        fun flushNextAsyncNotify(executed: Boolean = !sensitiveInput && !localOnlyMode): Boolean {
            val next = pendingAsyncCompletions.removeFirstOrNull() ?: return false
            next(executed)
            return true
        }
    }

    // ------------------------------------------------------------------ 1. onAvailable 350ms debounce & gates

    @Test
    fun onAvailableDebounces350msClearsLatenciesAndWakesUpOnlyWhenVisibleAndEligible() {
        val scheduler = FakeDebounceScheduler()
        val hooks = FakeHooks().apply {
            latencies.addLast(10L)
            latencies.addLast(12L)
            activePeerChannel = PeerChannelLabels.CHANNEL_LAN
        }
        val coordinator = NetworkReconnectCoordinator(scheduler, hooks)

        // Rapid Wi-Fi -> 5G flaps at t=0 and t=200ms collapse into one execution at t=550ms.
        coordinator.onNetworkAvailable()
        assertEquals(1, scheduler.pendingCount())
        scheduler.advanceBy(200L)
        coordinator.onNetworkAvailable()
        assertEquals(1, scheduler.pendingCount())

        // Still inside the 350ms window after the second callback: zero actions yet.
        scheduler.advanceBy(349L)
        assertEquals(0, hooks.notifyNetworkChangedCalls)
        assertEquals(0, hooks.triggerWakeupCalls)
        assertEquals(2, hooks.latencies.size)

        // At t=550ms (350ms after second onAvailable), reconnect executes exactly once.
        scheduler.advanceBy(1L)
        assertEquals(0, scheduler.pendingCount())
        assertTrue(hooks.latencies.isEmpty())
        assertEquals(null, hooks.activePeerChannel)
        assertEquals(1, hooks.cancelP2pWakeupCalls)
        assertEquals(1, hooks.notifyNetworkChangedCalls)
        assertEquals(1, hooks.triggerWakeupCalls)
        assertTrue(
            "notifyNetworkChanged must complete before triggerLazyPeerWakeup",
            hooks.events.indexOf("notifyNetworkChanged") < hooks.events.indexOf("triggerLazyPeerWakeup"),
        )
    }

    @Test
    fun onAvailableNeverWakesUpWhenKeyboardHiddenLocalOnlyOrUnpaired() {
        // Hidden keyboard: rebinds local socket and clears latencies, never dials, and skips top bar refresh.
        run {
            val scheduler = FakeDebounceScheduler()
            val hooks = FakeHooks().apply {
                inputViewVisible = false
                latencies.addLast(11L)
            }
            val coordinator = NetworkReconnectCoordinator(scheduler, hooks)
            coordinator.onNetworkAvailable()
            scheduler.advanceBy(NetworkReconnectCoordinator.NETWORK_RECONNECT_DEBOUNCE_MS)

            assertTrue(hooks.latencies.isEmpty())
            assertEquals(1, hooks.notifyNetworkChangedCalls)
            assertEquals(0, hooks.triggerWakeupCalls)
            assertEquals(0, hooks.refreshTopBarCalls)
        }

        // RunMode.LOCAL_ONLY: zero notifyNetworkChanged and zero wakeup, records pending rebind.
        run {
            val scheduler = FakeDebounceScheduler()
            val hooks = FakeHooks().apply {
                localOnlyMode = true
                latencies.addLast(15L)
            }
            val coordinator = NetworkReconnectCoordinator(scheduler, hooks)
            coordinator.onNetworkAvailable()
            scheduler.advanceBy(NetworkReconnectCoordinator.NETWORK_RECONNECT_DEBOUNCE_MS)

            assertTrue(hooks.latencies.isEmpty())
            assertEquals(0, hooks.notifyNetworkChangedCalls)
            assertEquals(0, hooks.triggerWakeupCalls)
            assertTrue(coordinator.hasPendingRebind)
        }

        // Unpaired device (hasConfiguredPeer == false): never triggers wakeup.
        run {
            val scheduler = FakeDebounceScheduler()
            val hooks = FakeHooks().apply { configuredPeer = false }
            val coordinator = NetworkReconnectCoordinator(scheduler, hooks)
            coordinator.onNetworkAvailable()
            scheduler.advanceBy(NetworkReconnectCoordinator.NETWORK_RECONNECT_DEBOUNCE_MS)

            assertEquals(1, hooks.notifyNetworkChangedCalls)
            assertEquals(0, hooks.triggerWakeupCalls)
        }
    }

    @Test
    fun onInputViewHiddenCancelsPendingDebounceAndPreservesPendingRebind() {
        val scheduler = FakeDebounceScheduler()
        val hooks = FakeHooks()
        val coordinator = NetworkReconnectCoordinator(scheduler, hooks)

        coordinator.onNetworkAvailable()
        assertTrue(coordinator.hasPendingDebounce)

        // Keyboard closes before 350ms elapses.
        hooks.inputViewVisible = false
        coordinator.onInputViewHidden()
        assertFalse(coordinator.hasPendingDebounce)
        assertTrue(coordinator.hasPendingRebind)

        scheduler.advanceBy(1_000L)
        assertEquals(0, hooks.notifyNetworkChangedCalls)
        assertEquals(0, hooks.triggerWakeupCalls)
        assertTrue(coordinator.consumePendingRebind())
        assertFalse(coordinator.consumePendingRebind())
    }

    // ------------------------------------------------------------------ 2. onLost rebinds & clears without blind dial

    @Test
    fun onLostCancelsDebounceCancelsWakeupClearsLatenciesRebindsAndNeverBlindDials() {
        val scheduler = FakeDebounceScheduler()
        val hooks = FakeHooks().apply {
            latencies.addLast(9L)
            latencies.addLast(14L)
            activePeerChannel = PeerChannelLabels.CHANNEL_LAN
        }
        val coordinator = NetworkReconnectCoordinator(scheduler, hooks)

        // Pending reconnect from an earlier onAvailable is cancelled by onLost.
        coordinator.onNetworkAvailable()
        assertTrue(coordinator.hasPendingDebounce)

        coordinator.onNetworkLost()
        assertFalse(coordinator.hasPendingDebounce)
        assertEquals(1, hooks.cancelP2pWakeupCalls)
        assertTrue(hooks.latencies.isEmpty())
        assertEquals(null, hooks.activePeerChannel)
        assertEquals(1, hooks.notifyNetworkChangedCalls)
        assertTrue(hooks.refreshTopBarCalls >= 1)
        assertEquals(0, hooks.triggerWakeupCalls)

        // Even after 350ms passes, no blind dial happens.
        scheduler.advanceBy(1_000L)
        assertEquals(0, hooks.triggerWakeupCalls)
    }

    @Test
    fun onLostInvalidatesInFlightOnAvailableAsyncCompletion() {
        val scheduler = FakeDebounceScheduler()
        val hooks = FakeHooks().apply { deferAsyncNotify = true }
        val coordinator = NetworkReconnectCoordinator(scheduler, hooks)

        coordinator.onNetworkAvailable()
        scheduler.advanceBy(NetworkReconnectCoordinator.NETWORK_RECONNECT_DEBOUNCE_MS)
        assertEquals(1, hooks.notifyNetworkChangedCalls)
        assertEquals(0, hooks.triggerWakeupCalls)

        // Network drops while onAvailable's notifyNetworkChanged is still running on p2pExecutor.
        coordinator.onNetworkLost()
        assertEquals(2, hooks.notifyNetworkChangedCalls)

        // Stale onAvailable completion returns to UI thread: must NOT trigger wakeup.
        assertTrue(hooks.flushNextAsyncNotify(executed = true))
        assertTrue(hooks.flushNextAsyncNotify(executed = true))
        assertEquals(0, hooks.triggerWakeupCalls)
    }

    // ------------------------------------------------------------------ 3. SAFE-001 password / incognito zero network + sync cancel

    @Test
    fun safe001BlocksAllNetworkWorkOnAvailableAndSyncCancelsWakeupOnSensitiveCutoff() {
        val scheduler = FakeDebounceScheduler()
        val hooks = FakeHooks().apply {
            latencies.addLast(10L)
            activePeerChannel = PeerChannelLabels.CHANNEL_RELAY
        }
        val coordinator = NetworkReconnectCoordinator(scheduler, hooks)

        // Pending reconnect is armed while in a normal field, then user taps a password field.
        coordinator.onNetworkAvailable()
        hooks.sensitiveInput = true
        hooks.epoch += 1uL
        coordinator.onSensitiveCutoff()

        assertFalse(coordinator.hasPendingDebounce)
        assertEquals(1, hooks.cancelP2pWakeupCalls)
        assertTrue(hooks.latencies.isEmpty())
        assertEquals(null, hooks.activePeerChannel)
        assertTrue(coordinator.hasPendingRebind)

        // Network switches while inside the password field: ZERO notifyNetworkChanged, ZERO wakeup, ZERO topBar clobber.
        val refreshesBefore = hooks.refreshTopBarCalls
        coordinator.onNetworkAvailable()
        scheduler.advanceBy(NetworkReconnectCoordinator.NETWORK_RECONNECT_DEBOUNCE_MS)
        assertEquals(0, hooks.notifyNetworkChangedCalls)
        assertEquals(0, hooks.triggerWakeupCalls)
        assertEquals(refreshesBefore, hooks.refreshTopBarCalls)
        assertTrue(coordinator.hasPendingRebind)

        // Network loss inside password field also performs zero network/socket calls and preserves privacy pill.
        coordinator.onNetworkLost()
        assertEquals(0, hooks.notifyNetworkChangedCalls)
        assertEquals(0, hooks.triggerWakeupCalls)
        assertEquals(refreshesBefore, hooks.refreshTopBarCalls)
        assertEquals(2, hooks.cancelP2pWakeupCalls)
        assertTrue(coordinator.consumePendingRebind())
    }

    @Test
    fun skippedAsyncNotifyRestoresPendingRebindOnLocalOnlyAndSensitiveTransitions() {
        // Case A: executeDebouncedReconnect queued notifyNetworkChanged, then user switches to LOCAL_ONLY
        // before p2pExecutor executes -> executor reports executed=false -> pendingNetworkRebind must be restored.
        run {
            val scheduler = FakeDebounceScheduler()
            val hooks = FakeHooks().apply { deferAsyncNotify = true }
            val coordinator = NetworkReconnectCoordinator(scheduler, hooks)

            coordinator.onNetworkAvailable()
            scheduler.advanceBy(NetworkReconnectCoordinator.NETWORK_RECONNECT_DEBOUNCE_MS)
            assertFalse(coordinator.hasPendingRebind)

            hooks.localOnlyMode = true
            coordinator.onLocalOnlyModeEntered()
            assertFalse(coordinator.hasPendingRebind)

            // Executor skipped notifyNetworkChanged because runMode == LOCAL_ONLY (executed = false).
            assertTrue(hooks.flushNextAsyncNotify(executed = false))
            assertEquals(0, hooks.triggerWakeupCalls)
            assertTrue(
                "Skipped async notifyNetworkChanged must restore pendingNetworkRebind",
                coordinator.hasPendingRebind,
            )

            // Switching back from LOCAL_ONLY must consume the restored pending rebind exactly once.
            hooks.localOnlyMode = false
            assertTrue(coordinator.consumePendingRebind())
            assertFalse(coordinator.consumePendingRebind())
        }

        // Case B: onNetworkLost queued notifyNetworkChanged, then user enters a password field (SAFE-001)
        // before p2pExecutor executes -> executor reports executed=false -> pendingNetworkRebind must be restored.
        run {
            val scheduler = FakeDebounceScheduler()
            val hooks = FakeHooks().apply { deferAsyncNotify = true }
            val coordinator = NetworkReconnectCoordinator(scheduler, hooks)

            coordinator.onNetworkLost()
            assertFalse(coordinator.hasPendingRebind)

            hooks.sensitiveInput = true
            hooks.epoch += 1uL
            coordinator.onSensitiveCutoff()
            assertFalse(coordinator.hasPendingRebind)

            assertTrue(hooks.flushNextAsyncNotify(executed = false))
            assertEquals(0, hooks.triggerWakeupCalls)
            assertTrue(
                "Skipped onNetworkLost notifyNetworkChanged must restore pendingNetworkRebind",
                coordinator.hasPendingRebind,
            )

            hooks.sensitiveInput = false
            assertTrue(coordinator.consumePendingRebind())
            assertFalse(coordinator.consumePendingRebind())
        }
    }

    @Test
    fun postDestroyIgnoresAllLateCallbacksAndNeverReschedulesOrTouchesState() {
        val scheduler = FakeDebounceScheduler()
        val hooks = FakeHooks().apply {
            deferAsyncNotify = true
            latencies.addLast(12L)
            activePeerChannel = PeerChannelLabels.CHANNEL_LAN
        }
        val coordinator = NetworkReconnectCoordinator(scheduler, hooks)

        // Arm an in-flight async notify and a pending debounce before onDestroy().
        coordinator.onNetworkAvailable()
        scheduler.advanceBy(NetworkReconnectCoordinator.NETWORK_RECONNECT_DEBOUNCE_MS)
        coordinator.onNetworkAvailable()
        assertTrue(coordinator.hasPendingDebounce)

        coordinator.onDestroy()
        assertTrue(coordinator.isDestroyed)
        assertFalse(coordinator.hasPendingDebounce)
        assertFalse(coordinator.hasPendingRebind)

        val cancelBefore = hooks.cancelP2pWakeupCalls
        val clearLatencyBefore = hooks.clearLatencyCalls
        val clearActivePeerBefore = hooks.clearActivePeerCalls
        val refreshBefore = hooks.refreshTopBarCalls
        val notifyBefore = hooks.notifyNetworkChangedCalls
        val wakeupBefore = hooks.triggerWakeupCalls

        // Restore a sentinel peer snapshot to ensure late callbacks never clobber global state.
        hooks.activePeerChannel = PeerChannelLabels.CHANNEL_RELAY
        hooks.latencies.addLast(88L)

        // Late Binder ConnectivityManager callbacks, lifecycle calls, and stale async completions after onDestroy().
        coordinator.onNetworkAvailable()
        coordinator.onNetworkLost()
        coordinator.onSensitiveCutoff()
        coordinator.onLocalOnlyModeEntered()
        coordinator.onInputViewHidden()
        coordinator.markPendingRebind()
        coordinator.onDestroy()
        assertTrue(hooks.flushNextAsyncNotify(executed = false))
        scheduler.advanceBy(1_000L)

        assertEquals(0, scheduler.pendingCount())
        assertFalse(coordinator.hasPendingDebounce)
        assertFalse(coordinator.hasPendingRebind)
        assertFalse(coordinator.consumePendingRebind())
        assertEquals(PeerChannelLabels.CHANNEL_RELAY, hooks.activePeerChannel)
        assertEquals(listOf(88L), hooks.latencies.toList())
        assertEquals(cancelBefore, hooks.cancelP2pWakeupCalls)
        assertEquals(clearLatencyBefore, hooks.clearLatencyCalls)
        assertEquals(clearActivePeerBefore, hooks.clearActivePeerCalls)
        assertEquals(refreshBefore, hooks.refreshTopBarCalls)
        assertEquals(notifyBefore, hooks.notifyNetworkChangedCalls)
        assertEquals(wakeupBefore, hooks.triggerWakeupCalls)
    }

    @Test
    fun enteringSensitiveContextDuringInFlightNotifyBlocksWakeupAndLocalOnlyDestroyCancelSync() {
        val scheduler = FakeDebounceScheduler()
        val hooks = FakeHooks().apply { deferAsyncNotify = true }
        val coordinator = NetworkReconnectCoordinator(scheduler, hooks)

        coordinator.onNetworkAvailable()
        scheduler.advanceBy(NetworkReconnectCoordinator.NETWORK_RECONNECT_DEBOUNCE_MS)

        // User enters password field while notifyNetworkChanged is in flight.
        hooks.sensitiveInput = true
        hooks.epoch += 1uL
        coordinator.onSensitiveCutoff()
        assertEquals(2, hooks.cancelP2pWakeupCalls)

        // Async completion arrives: must not dial and must flag pending rebind.
        assertTrue(hooks.flushNextAsyncNotify(executed = true))
        assertEquals(0, hooks.triggerWakeupCalls)
        assertTrue(coordinator.hasPendingRebind)

        // Switching to LOCAL_ONLY and onDestroy also cancel pending debounce and cancelP2pWakeupSync.
        hooks.sensitiveInput = false
        coordinator.onNetworkAvailable()
        hooks.localOnlyMode = true
        coordinator.onLocalOnlyModeEntered()
        assertFalse(coordinator.hasPendingDebounce)
        assertEquals(3, hooks.cancelP2pWakeupCalls)

        coordinator.onDestroy()
        assertEquals(4, hooks.cancelP2pWakeupCalls)
    }

    // ------------------------------------------------------------------ 4. TopBar & SettingsActivity channel labels + RTT reset

    @Test
    fun topBarAndSettingsLabelsDistinguishRelayFromDirectChannels() {
        // Smart collaborative top bar prefix
        assertEquals("PC 中继", PeerChannelLabels.topBarPrefix(RunMode.SMART_COLLABORATIVE, "MANKA-PC", "RELAY"))
        assertEquals("PC 协同", PeerChannelLabels.topBarPrefix(RunMode.SMART_COLLABORATIVE, "MANKA-PC", "LAN"))
        assertEquals("PC 协同", PeerChannelLabels.topBarPrefix(RunMode.SMART_COLLABORATIVE, "MANKA-PC", "IPv6"))
        assertEquals("PC 协同", PeerChannelLabels.topBarPrefix(RunMode.SMART_COLLABORATIVE, "MANKA-PC", "STUN"))
        assertEquals("PC 协同", PeerChannelLabels.topBarPrefix(RunMode.SMART_COLLABORATIVE, null, null))

        // PC_GEEK top bar prefix
        assertEquals("⚡WorkPC中继", PeerChannelLabels.topBarPrefix(RunMode.PC_GEEK, "WorkPC", "RELAY"))
        assertEquals("⚡PC中继", PeerChannelLabels.topBarPrefix(RunMode.PC_GEEK, null, "RELAY"))
        assertEquals("⚡WorkPC", PeerChannelLabels.topBarPrefix(RunMode.PC_GEEK, "WorkPC", "LAN"))
        assertEquals("⚡PC", PeerChannelLabels.topBarPrefix(RunMode.PC_GEEK, "", "STUN"))

        // SettingsActivity paired-peer channel badge mapping
        assertEquals("局域网", PeerChannelLabels.settingsChannelBadge("LAN"))
        assertEquals("IPv6 直连", PeerChannelLabels.settingsChannelBadge("IPv6"))
        assertEquals("打洞", PeerChannelLabels.settingsChannelBadge("STUN"))
        assertEquals("中继", PeerChannelLabels.settingsChannelBadge("RELAY"))
        assertEquals("打洞", PeerChannelLabels.settingsChannelBadge("UNKNOWN"))
    }

    @Test
    fun channelTransitionsAlwaysTriggerLatencyClear() {
        assertTrue(PeerChannelLabels.shouldClearLatenciesOnChannelChange("LAN", "RELAY"))
        assertTrue(PeerChannelLabels.shouldClearLatenciesOnChannelChange("RELAY", "LAN"))
        assertTrue(PeerChannelLabels.shouldClearLatenciesOnChannelChange("STUN", "RELAY"))
        assertTrue(PeerChannelLabels.shouldClearLatenciesOnChannelChange("LAN", null))
        assertTrue(PeerChannelLabels.shouldClearLatenciesOnChannelChange(null, "RELAY"))
        assertFalse(PeerChannelLabels.shouldClearLatenciesOnChannelChange("LAN", "LAN"))
        assertFalse(PeerChannelLabels.shouldClearLatenciesOnChannelChange("RELAY", "RELAY"))
        assertFalse(PeerChannelLabels.shouldClearLatenciesOnChannelChange(null, null))
    }
}
