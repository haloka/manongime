package link.socie.ime.p2p

import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertTrue
import org.junit.Test

class PeerLinkStateCoordinatorTest {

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

        fun pendingCount(): Int = tasks.size

        fun nextDelayMs(): Long? = tasks.minOfOrNull { it.runAtMs - nowMs }

        fun advanceBy(deltaMs: Long) {
            nowMs += deltaMs
            while (true) {
                val due = tasks.filter { it.runAtMs <= nowMs }.minByOrNull { it.runAtMs } ?: break
                tasks.remove(due)
                due.runnable.run()
            }
        }
    }

    private class FakeHooks : PeerLinkStateCoordinator.Hooks {
        var inputViewVisible = true
        var sensitiveInput = false
        var localOnlyMode = false
        var configuredPeer = true
        var activePeer = false
        var remoteBackoff = false

        var cancelCalls = 0
        var backoffReelectCalls = 0
        var stateChangedCalls = 0
        val dispatched = ArrayList<Pair<Long, Boolean>>()

        override fun isInputViewVisible(): Boolean = inputViewVisible
        override fun isSensitiveInput(): Boolean = sensitiveInput
        override fun isLocalOnlyMode(): Boolean = localOnlyMode
        override fun hasConfiguredPeer(): Boolean = configuredPeer
        override fun hasActivePeer(): Boolean = activePeer
        override fun isRemoteBackoff(): Boolean = remoteBackoff

        override fun cancelInFlightWakeupSync() {
            cancelCalls += 1
        }

        override fun dispatchWakeupAsync(seq: Long, force: Boolean) {
            dispatched += seq to force
        }

        override fun dispatchBackoffReelectAsync() {
            backoffReelectCalls += 1
        }

        override fun onStateChanged() {
            stateChangedCalls += 1
        }
    }

    @Test
    fun keyboardShownEntersConnectingImmediatelyAndSchedulesBackoffAutoRetryWithCountdown() {
        val scheduler = FakeScheduler()
        val hooks = FakeHooks()
        val coord = PeerLinkStateCoordinator(scheduler, hooks) { scheduler.nowMs }

        coord.onKeyboardShown()
        assertEquals(PeerLinkStateCoordinator.Phase.CONNECTING, coord.phase)
        assertEquals(1, hooks.dispatched.size)
        assertEquals(false, hooks.dispatched[0].second)
        val seq1 = hooks.dispatched[0].first
        assertEquals(seq1, coord.currentAttemptSeq)

        // First dial fails with Rust reporting 4,900 ms cooldown -> schedules retry after 5,150 ms.
        coord.onWakeupFinished(seq1, connected = false, rustCooldownMs = 4_900L)
        assertEquals(PeerLinkStateCoordinator.Phase.WAITING_RETRY, coord.phase)
        assertTrue(coord.hasPendingRetry)
        assertEquals(5_150L, scheduler.nextDelayMs())
        assertEquals(6, coord.remainingRetrySeconds())

        // Advancing before timer fires updates countdown without dialing prematurely.
        scheduler.advanceBy(3_000L)
        assertEquals(1, hooks.dispatched.size)
        assertEquals(3, coord.remainingRetrySeconds())

        // Advancing past timer automatically kicks off attempt #2.
        scheduler.advanceBy(2_200L)
        assertEquals(PeerLinkStateCoordinator.Phase.CONNECTING, coord.phase)
        assertEquals(2, hooks.dispatched.size)
        val seq2 = hooks.dispatched[1].first

        // Attempt #2 succeeds -> transitions to CONNECTED and resets failure counter.
        hooks.activePeer = true
        coord.onWakeupFinished(seq2, connected = true, rustCooldownMs = 0L)
        assertEquals(PeerLinkStateCoordinator.Phase.CONNECTED, coord.phase)
        assertFalse(coord.hasPendingRetry)
        assertEquals(0, coord.consecutiveFailures)
        assertEquals(0, coord.remainingRetrySeconds())
    }

    @Test
    fun userTapDuringWaitingRetryCancelsTimerAndForcesImmediateReconnect() {
        val scheduler = FakeScheduler()
        val hooks = FakeHooks()
        val coord = PeerLinkStateCoordinator(scheduler, hooks) { scheduler.nowMs }

        coord.onKeyboardShown()
        val seq1 = hooks.dispatched.last().first
        coord.onWakeupFinished(seq1, connected = false, rustCooldownMs = 15_000L)
        assertEquals(PeerLinkStateCoordinator.Phase.WAITING_RETRY, coord.phase)
        assertTrue(coord.hasPendingRetry)

        // User taps the chip -> cancels waiting timer, aborts stale wakeup, dispatches force=true.
        val tap1 = coord.onUserTapStatusChip()
        assertEquals(PeerLinkStateCoordinator.TapOutcome.TRIGGERED_RECONNECT, tap1)
        assertEquals(PeerLinkStateCoordinator.Phase.CONNECTING, coord.phase)
        assertFalse(coord.hasPendingRetry)
        assertEquals(1, hooks.cancelCalls)
        assertEquals(2, hooks.dispatched.size)
        assertEquals(true, hooks.dispatched[1].second)

        // Repeated tap while already connecting is debounced cleanly without interrupting handshake.
        val tap2 = coord.onUserTapStatusChip()
        assertEquals(PeerLinkStateCoordinator.TapOutcome.ALREADY_CONNECTING, tap2)
        assertEquals(2, hooks.dispatched.size)

        // Stale seq1 completion arriving late is ignored.
        coord.onWakeupFinished(seq1, connected = false, rustCooldownMs = 30_000L)
        assertEquals(PeerLinkStateCoordinator.Phase.CONNECTING, coord.phase)
    }

    @Test
    fun wakeupAbortedAndReopenCancelStaleInFlightDialWithoutDeadlock() {
        val scheduler = FakeScheduler()
        val hooks = FakeHooks()
        val coord = PeerLinkStateCoordinator(scheduler, hooks) { scheduler.nowMs }

        coord.onKeyboardShown()
        val seq1 = hooks.dispatched.last().first
        assertEquals(PeerLinkStateCoordinator.Phase.CONNECTING, coord.phase)

        // Rapid hide + re-open cancels stale in-flight dial before starting seq2.
        coord.onKeyboardShown()
        assertEquals(1, hooks.cancelCalls)
        assertEquals(2, hooks.dispatched.size)
        val seq2 = hooks.dispatched.last().first

        // Early bail-out on current seq releases CONNECTING back to clickable WAITING_RETRY.
        coord.onWakeupAborted(seq1) // stale seq ignored
        assertEquals(PeerLinkStateCoordinator.Phase.CONNECTING, coord.phase)
        coord.onWakeupAborted(seq2) // active seq released
        assertEquals(PeerLinkStateCoordinator.Phase.WAITING_RETRY, coord.phase)
    }

    @Test
    fun hiddenKeyboardStopsBackgroundRetryTimersZeroBatteryDraw() {
        val scheduler = FakeScheduler()
        val hooks = FakeHooks()
        val coord = PeerLinkStateCoordinator(scheduler, hooks) { scheduler.nowMs }

        coord.onKeyboardShown()
        val seq1 = hooks.dispatched.last().first
        coord.onWakeupFinished(seq1, connected = false, rustCooldownMs = 5_000L)
        assertEquals(1, scheduler.pendingCount())

        // Keyboard closes -> timer is immediately removed, advancing 60s triggers zero dials.
        hooks.inputViewVisible = false
        coord.onInputViewHidden()
        assertFalse(coord.hasPendingRetry)
        assertEquals(0, scheduler.pendingCount())
        scheduler.advanceBy(60_000L)
        assertEquals(1, hooks.dispatched.size)
    }

    @Test
    fun safe001SensitiveCutoffCancelsPendingTimersAndDropsLateWakeupResults() {
        val scheduler = FakeScheduler()
        val hooks = FakeHooks()
        val coord = PeerLinkStateCoordinator(scheduler, hooks) { scheduler.nowMs }

        coord.onKeyboardShown()
        val seq1 = hooks.dispatched.last().first

        // Enter password field -> SAFE-001 immediate cutoff.
        hooks.sensitiveInput = true
        coord.onSensitiveCutoff()
        assertEquals(PeerLinkStateCoordinator.Phase.IDLE_LOCAL, coord.phase)
        assertEquals(1, hooks.cancelCalls)
        assertFalse(coord.hasPendingRetry)

        // Late completion from seq1 must be ignored and must not schedule any retry.
        coord.onWakeupFinished(seq1, connected = false, rustCooldownMs = 5_000L)
        assertEquals(PeerLinkStateCoordinator.Phase.IDLE_LOCAL, coord.phase)
        assertFalse(coord.hasPendingRetry)

        // Tapping chip in password field is a strict no-op.
        assertEquals(PeerLinkStateCoordinator.TapOutcome.LOCAL_ONLY, coord.onUserTapStatusChip())
    }

    @Test
    fun connectedTapShowsInfoAndBackoffTapTriggersReelect() {
        val scheduler = FakeScheduler()
        val hooks = FakeHooks().apply { activePeer = true }
        val coord = PeerLinkStateCoordinator(scheduler, hooks) { scheduler.nowMs }

        coord.onKeyboardShown()
        assertEquals(PeerLinkStateCoordinator.Phase.CONNECTED, coord.phase)
        assertEquals(PeerLinkStateCoordinator.TapOutcome.SHOW_CONNECTED_INFO, coord.onUserTapStatusChip())

        // Remote circuit-breaker backoff active -> tapping chip triggers immediate drift reelect.
        hooks.remoteBackoff = true
        assertEquals(
            PeerLinkStateCoordinator.TapOutcome.TRIGGERED_BACKOFF_REELECT,
            coord.onUserTapStatusChip(),
        )
        assertEquals(PeerLinkStateCoordinator.Phase.CONNECTING, coord.phase)
        assertEquals(1, hooks.backoffReelectCalls)

        // If drift reelect bails early, syncState(allowExitConnecting = true) recovers cleanly.
        hooks.activePeer = false
        coord.syncState(allowExitConnecting = true)
        assertEquals(PeerLinkStateCoordinator.Phase.WAITING_RETRY, coord.phase)
    }

    @Test
    fun peerLostMidSessionSelfHealsWithJitterMarginAndSkipsRetryWhenNetworkLost() {
        val scheduler = FakeScheduler()
        val hooks = FakeHooks().apply { activePeer = true }
        val coord = PeerLinkStateCoordinator(scheduler, hooks) { scheduler.nowMs }

        coord.onKeyboardShown()
        assertEquals(PeerLinkStateCoordinator.Phase.CONNECTED, coord.phase)

        // Socket died mid-typing -> WAITING_RETRY + auto-retry timer armed with 250ms jitter margin.
        hooks.activePeer = false
        coord.onPeerLost(scheduleRetryIfVisible = true)
        assertEquals(PeerLinkStateCoordinator.Phase.WAITING_RETRY, coord.phase)
        assertTrue(coord.hasPendingRetry)
        assertEquals(5_250L, scheduler.nextDelayMs())
        scheduler.advanceBy(5_000L)
        assertEquals(0, hooks.dispatched.size)
        scheduler.advanceBy(250L)
        assertEquals(PeerLinkStateCoordinator.Phase.CONNECTING, coord.phase)
        assertEquals(1, hooks.dispatched.size)

        // Network completely lost -> WAITING_RETRY without blind-dial timer.
        coord.onPeerLost(scheduleRetryIfVisible = false)
        assertEquals(PeerLinkStateCoordinator.Phase.WAITING_RETRY, coord.phase)
        assertFalse(coord.hasPendingRetry)
    }

    @Test
    fun terminalProtocolMismatchSuppressesAutoRetryUntilManualTap() {
        val scheduler = FakeScheduler()
        val hooks = FakeHooks()
        val coord = PeerLinkStateCoordinator(scheduler, hooks) { scheduler.nowMs }

        coord.onKeyboardShown()
        val seq1 = hooks.dispatched[0].first

        // Protocol mismatch (426 / 4004) or quota fuse (4008 / 4009) stops pointless auto-retries.
        coord.onWakeupFinished(
            seq = seq1,
            connected = false,
            rustCooldownMs = 60_000L,
            suppressAutoRetry = true,
        )
        assertEquals(PeerLinkStateCoordinator.Phase.WAITING_RETRY, coord.phase)
        assertFalse(coord.hasPendingRetry)
        assertEquals(0L, coord.nextRetryDelayMs)
        scheduler.advanceBy(120_000L)
        assertEquals(1, hooks.dispatched.size)

        // Manual user tap after upgrading can still explicitly trigger a forced probe.
        assertEquals(PeerLinkStateCoordinator.TapOutcome.TRIGGERED_RECONNECT, coord.onUserTapStatusChip())
        assertEquals(2, hooks.dispatched.size)
        assertTrue(hooks.dispatched[1].second)
    }
}
