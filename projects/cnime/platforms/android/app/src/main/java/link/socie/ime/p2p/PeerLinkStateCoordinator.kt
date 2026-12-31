package link.socie.ime.p2p

/**
 * Coordinates the Android keyboard top-bar P2P connection lifecycle:
 * - Immediate `CONNECTING` presentation when waking up (never flashing a misleading offline badge
 *   before a dial attempt even completes),
 * - Backoff-aligned automatic retry ONLY while the soft keyboard is visible (`inputViewVisible`),
 *   non-sensitive (`SAFE-001`), and not `LOCAL_ONLY` (zero background battery draw when hidden),
 * - One-tap manual reconnect that cancels any pending retry timer / stalled dial and bypasses
 *   Rust reconnect cooldown + stale Hub cache,
 * - Sequence-tagged (`currentAttemptSeq`) wakeup lifecycle so stale dials/mDNS callbacks cannot
 *   overwrite newer attempts and early-exit paths never deadlock in `CONNECTING`.
 *
 * Pure JVM (zero Android View dependencies) so every timing, race, and `SAFE-001` invariant is
 * deterministically tested on the host JVM.
 */
class PeerLinkStateCoordinator(
    private val scheduler: RetryScheduler,
    private val hooks: Hooks,
    private val clock: Clock = Clock { System.nanoTime() / 1_000_000L },
) {
    interface RetryScheduler {
        fun postDelayed(delayMs: Long, runnable: Runnable)
        fun removeCallbacks(runnable: Runnable)
    }

    fun interface Clock {
        fun nowMs(): Long
    }

    enum class Phase {
        IDLE_LOCAL,
        CONNECTING,
        CONNECTED,
        WAITING_RETRY,
    }

    enum class TapOutcome {
        LOCAL_ONLY,
        ALREADY_CONNECTING,
        SHOW_CONNECTED_INFO,
        TRIGGERED_RECONNECT,
        TRIGGERED_BACKOFF_REELECT,
    }

    interface Hooks {
        fun isInputViewVisible(): Boolean
        fun isSensitiveInput(): Boolean
        fun isLocalOnlyMode(): Boolean
        fun hasConfiguredPeer(): Boolean
        fun hasActivePeer(): Boolean
        fun isRemoteBackoff(): Boolean
        fun cancelInFlightWakeupSync()
        fun dispatchWakeupAsync(seq: Long, force: Boolean)
        fun dispatchBackoffReelectAsync()
        fun onStateChanged()
    }

    var phase: Phase = Phase.IDLE_LOCAL
        private set

    var consecutiveFailures: Int = 0
        private set

    var nextRetryDelayMs: Long = 0L
        private set

    var retryDeadlineMs: Long = 0L
        private set

    @Volatile
    var currentAttemptSeq: Long = 0L
        private set

    private var pendingRetry: Runnable? = null
    private var destroyed: Boolean = false

    val hasPendingRetry: Boolean
        get() = pendingRetry != null

    val isDestroyed: Boolean
        get() = destroyed

    /** Whole seconds remaining until the next automatic retry (0 if no timer is armed). */
    fun remainingRetrySeconds(): Int {
        if (!hasPendingRetry || retryDeadlineMs <= 0L) return 0
        val rem = retryDeadlineMs - clock.nowMs()
        if (rem <= 0L) return 0
        return ((rem + 999L) / 1000L).toInt()
    }

    private fun isPeerEligible(): Boolean =
        !hooks.isSensitiveInput() && !hooks.isLocalOnlyMode() && hooks.hasConfiguredPeer()

    /**
     * Synchronizes [phase] with current eligibility / active peer state without starting a new dial.
     * Pass [allowExitConnecting] = `true` when an async backoff re-elect bailed out early.
     */
    fun syncState(allowExitConnecting: Boolean = false) {
        if (destroyed) return
        val next = when {
            !isPeerEligible() -> {
                cancelPendingRetry()
                consecutiveFailures = 0
                nextRetryDelayMs = 0L
                Phase.IDLE_LOCAL
            }
            hooks.hasActivePeer() -> {
                cancelPendingRetry()
                consecutiveFailures = 0
                nextRetryDelayMs = 0L
                Phase.CONNECTED
            }
            phase == Phase.CONNECTING && !allowExitConnecting -> Phase.CONNECTING
            else -> Phase.WAITING_RETRY
        }
        if (next != phase) {
            phase = next
            hooks.onStateChanged()
        }
    }

    /**
     * Called when the soft keyboard becomes visible (`onStartInputView`) in a non-sensitive editor.
     * Immediately cancels any stale in-flight dial, transitions to [Phase.CONNECTING], and wakes up.
     */
    fun onKeyboardShown() {
        if (destroyed) return
        cancelPendingRetry()
        if (!isPeerEligible()) {
            phase = Phase.IDLE_LOCAL
            consecutiveFailures = 0
            nextRetryDelayMs = 0L
            hooks.onStateChanged()
            return
        }
        if (hooks.hasActivePeer()) {
            phase = Phase.CONNECTED
            consecutiveFailures = 0
            nextRetryDelayMs = 0L
            hooks.onStateChanged()
            return
        }
        if (phase == Phase.CONNECTING) {
            hooks.cancelInFlightWakeupSync()
        }
        startWakeup(force = false)
    }

    /**
     * Explicitly kicks off a peer wakeup (e.g. after network availability, mode switch, or reload).
     */
    fun requestWakeup(force: Boolean = false): Boolean {
        if (destroyed) return false
        if (!isPeerEligible()) {
            cancelPendingRetry()
            phase = Phase.IDLE_LOCAL
            nextRetryDelayMs = 0L
            hooks.onStateChanged()
            return false
        }
        if (hooks.hasActivePeer() && !force) {
            cancelPendingRetry()
            consecutiveFailures = 0
            nextRetryDelayMs = 0L
            phase = Phase.CONNECTED
            hooks.onStateChanged()
            return false
        }
        if (force || phase == Phase.CONNECTING) {
            hooks.cancelInFlightWakeupSync()
        }
        startWakeup(force = force)
        return true
    }

    /**
     * Handles the user tapping the TopBar link status chip.
     */
    fun onUserTapStatusChip(): TapOutcome {
        if (destroyed || !isPeerEligible()) {
            return TapOutcome.LOCAL_ONLY
        }
        if (phase == Phase.CONNECTING) {
            return TapOutcome.ALREADY_CONNECTING
        }
        if (hooks.hasActivePeer()) {
            if (hooks.isRemoteBackoff()) {
                cancelPendingRetry()
                currentAttemptSeq += 1L
                phase = Phase.CONNECTING
                nextRetryDelayMs = 0L
                hooks.onStateChanged()
                hooks.dispatchBackoffReelectAsync()
                return TapOutcome.TRIGGERED_BACKOFF_REELECT
            }
            return TapOutcome.SHOW_CONNECTED_INFO
        }
        hooks.cancelInFlightWakeupSync()
        consecutiveFailures = 0
        startWakeup(force = true)
        return TapOutcome.TRIGGERED_RECONNECT
    }

    /**
     * Releases [Phase.CONNECTING] cleanly when [Hooks.dispatchWakeupAsync] bailed out before dialing
     * (e.g. null session, executor rejected, or stale guard) so the chip never deadlocks.
     */
    fun onWakeupAborted(seq: Long) {
        if (destroyed || seq != currentAttemptSeq) return
        syncState(allowExitConnecting = true)
    }

    /**
     * Completes an asynchronous wakeup dispatched via [Hooks.dispatchWakeupAsync].
     * Stale callbacks (superseded by a newer attempt, hide, or `SAFE-001` cutoff) are ignored.
     * When [suppressAutoRetry] is `true` (e.g. terminal protocol mismatch `426`/`4004` or quota
     * fuse `4008`/`4009`), transitions to [Phase.WAITING_RETRY] without arming automatic retries.
     */
    fun onWakeupFinished(
        seq: Long,
        connected: Boolean,
        rustCooldownMs: Long,
        suppressAutoRetry: Boolean = false,
    ) {
        if (destroyed || seq != currentAttemptSeq) return
        cancelPendingRetry()
        if (!isPeerEligible()) {
            phase = Phase.IDLE_LOCAL
            consecutiveFailures = 0
            nextRetryDelayMs = 0L
            hooks.onStateChanged()
            return
        }
        if (connected || hooks.hasActivePeer()) {
            consecutiveFailures = 0
            nextRetryDelayMs = 0L
            phase = Phase.CONNECTED
            hooks.onStateChanged()
            return
        }
        consecutiveFailures += 1
        phase = Phase.WAITING_RETRY
        if (suppressAutoRetry) {
            nextRetryDelayMs = 0L
            hooks.onStateChanged()
            return
        }
        val delayMs = computeNextRetryDelayMs(rustCooldownMs, consecutiveFailures)
        nextRetryDelayMs = delayMs
        if (hooks.isInputViewVisible()) {
            scheduleAutoRetry(delayMs)
        }
        hooks.onStateChanged()
    }

    /**
     * Called when an out-of-band path (e.g. mDNS discovery or drift re-election) establishes a peer.
     */
    fun onExternalConnected() {
        if (destroyed) return
        cancelPendingRetry()
        currentAttemptSeq += 1L
        if (!isPeerEligible()) {
            phase = Phase.IDLE_LOCAL
            nextRetryDelayMs = 0L
        } else {
            consecutiveFailures = 0
            nextRetryDelayMs = 0L
            phase = Phase.CONNECTED
        }
        hooks.onStateChanged()
    }

    /**
     * Called when an active connection drops mid-session (e.g. rerank observed dead socket, or
     * network lost). When [scheduleRetryIfVisible] is `true` and the keyboard is open, arms a
     * bounded automatic retry with [COOLDOWN_JITTER_MARGIN_MS] alignment over Rust cooldown.
     */
    fun onPeerLost(scheduleRetryIfVisible: Boolean, rustCooldownMs: Long = 0L) {
        if (destroyed) return
        cancelPendingRetry()
        currentAttemptSeq += 1L
        if (!isPeerEligible()) {
            phase = Phase.IDLE_LOCAL
            consecutiveFailures = 0
            nextRetryDelayMs = 0L
            hooks.onStateChanged()
            return
        }
        phase = Phase.WAITING_RETRY
        if (scheduleRetryIfVisible && hooks.isInputViewVisible()) {
            val base = if (rustCooldownMs > 0L) rustCooldownMs else FALLBACK_BACKOFF_MS[0]
            val delayMs = (base + COOLDOWN_JITTER_MARGIN_MS).coerceIn(MIN_RETRY_DELAY_MS, MAX_RETRY_DELAY_MS)
            nextRetryDelayMs = delayMs
            scheduleAutoRetry(delayMs)
        } else {
            nextRetryDelayMs = 0L
        }
        hooks.onStateChanged()
    }

    /**
     * Called when the soft keyboard hides (`onFinishInputView`) or enters idle sleep: immediately
     * cancels any pending retry timer so hidden keyboards draw zero background battery.
     */
    fun onInputViewHidden() {
        if (destroyed) return
        cancelPendingRetry()
        nextRetryDelayMs = 0L
    }

    /**
     * `SAFE-001`: entering a password/sensitive input field cancels all timers and invalidates
     * in-flight wakeup callbacks immediately.
     */
    fun onSensitiveCutoff() {
        if (destroyed) return
        currentAttemptSeq += 1L
        cancelPendingRetry()
        consecutiveFailures = 0
        nextRetryDelayMs = 0L
        phase = Phase.IDLE_LOCAL
        hooks.cancelInFlightWakeupSync()
    }

    fun onLocalOnlyModeEntered() {
        if (destroyed) return
        currentAttemptSeq += 1L
        cancelPendingRetry()
        consecutiveFailures = 0
        nextRetryDelayMs = 0L
        phase = Phase.IDLE_LOCAL
        hooks.cancelInFlightWakeupSync()
        hooks.onStateChanged()
    }

    fun onDestroy() {
        if (destroyed) return
        destroyed = true
        currentAttemptSeq += 1L
        cancelPendingRetry()
        nextRetryDelayMs = 0L
    }

    private fun startWakeup(force: Boolean) {
        cancelPendingRetry()
        val seq = ++currentAttemptSeq
        phase = Phase.CONNECTING
        nextRetryDelayMs = 0L
        hooks.onStateChanged()
        hooks.dispatchWakeupAsync(seq, force)
    }

    private fun scheduleAutoRetry(delayMs: Long) {
        cancelPendingRetry()
        val clamped = delayMs.coerceIn(MIN_RETRY_DELAY_MS, MAX_RETRY_DELAY_MS)
        retryDeadlineMs = clock.nowMs() + clamped
        val r = Runnable {
            pendingRetry = null
            retryDeadlineMs = 0L
            if (destroyed || !hooks.isInputViewVisible() || !isPeerEligible()) {
                syncState()
                return@Runnable
            }
            if (hooks.hasActivePeer()) {
                syncState()
                return@Runnable
            }
            startWakeup(force = false)
        }
        pendingRetry = r
        scheduler.postDelayed(clamped, r)
    }

    private fun cancelPendingRetry() {
        pendingRetry?.let { scheduler.removeCallbacks(it) }
        pendingRetry = null
        retryDeadlineMs = 0L
    }

    companion object {
        const val MIN_RETRY_DELAY_MS = 2_000L
        const val MAX_RETRY_DELAY_MS = 60_500L
        const val COOLDOWN_JITTER_MARGIN_MS = 250L
        private val FALLBACK_BACKOFF_MS = longArrayOf(5_000L, 15_000L, 30_000L, 60_000L)

        fun computeNextRetryDelayMs(rustCooldownMs: Long, consecutiveFailures: Int): Long {
            val target = if (rustCooldownMs > 0L) {
                rustCooldownMs + COOLDOWN_JITTER_MARGIN_MS
            } else {
                val idx = (consecutiveFailures - 1).coerceIn(0, FALLBACK_BACKOFF_MS.lastIndex)
                FALLBACK_BACKOFF_MS[idx] + COOLDOWN_JITTER_MARGIN_MS
            }
            return target.coerceIn(MIN_RETRY_DELAY_MS, MAX_RETRY_DELAY_MS)
        }
    }
}
