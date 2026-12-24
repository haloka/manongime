package link.socie.ime.p2p

/**
 * Coordinates Android `ConnectivityManager.NetworkCallback` debounced reconnects, lock-free
 * cancellation of in-flight P2P wakeup dials, latency sample clearing, and `SAFE-001` /
 * `LOCAL_ONLY` / hidden-keyboard privacy gating.
 *
 * All public methods are expected to be invoked on the UI thread (or a single serialized thread in
 * unit tests).
 */
class NetworkReconnectCoordinator(
    private val scheduler: DebounceScheduler,
    private val hooks: Hooks,
    private val debounceMs: Long = NETWORK_RECONNECT_DEBOUNCE_MS,
) {

    interface DebounceScheduler {
        fun postDelayed(delayMs: Long, runnable: Runnable)
        fun removeCallbacks(runnable: Runnable)
    }

    interface Hooks {
        fun isInputViewVisible(): Boolean
        fun isSensitiveInput(): Boolean
        fun isLocalOnlyMode(): Boolean
        fun hasConfiguredPeer(): Boolean
        fun currentEpoch(): ULong
        fun cancelP2pWakeupSync()
        fun clearLatencySamples()
        fun clearActivePeer()
        fun refreshTopBar()
        fun runNotifyNetworkChangedAsync(onDoneOnMain: (executed: Boolean) -> Unit)
        fun triggerLazyPeerWakeup()
    }

    private var pendingDebounce: Runnable? = null
    private var pendingNetworkRebind: Boolean = false
    private var eventSeq: Long = 0L
    private var destroyed: Boolean = false

    val hasPendingDebounce: Boolean
        get() = pendingDebounce != null

    val hasPendingRebind: Boolean
        get() = pendingNetworkRebind

    val isDestroyed: Boolean
        get() = destroyed

    /**
     * Handles `ConnectivityManager.NetworkCallback.onAvailable`: resets the 350 ms debounce window
     * so rapid Wi-Fi <-> cellular transitions collapse into a single socket rebind and (when
     * strictly eligible) a single lazy wakeup.
     */
    fun onNetworkAvailable() {
        if (destroyed) return
        eventSeq += 1L
        cancelPendingDebounce()
        val runnable = Runnable {
            pendingDebounce = null
            executeDebouncedReconnect()
        }
        pendingDebounce = runnable
        scheduler.postDelayed(debounceMs, runnable)
    }

    /**
     * Handles `ConnectivityManager.NetworkCallback.onLost`: cancels any pending reconnect debounce,
     * synchronously cancels any in-flight wakeup dial, clears stale latency/peer state, rebinds
     * sockets off the UI thread (unless suppressed by `SAFE-001`/`LOCAL_ONLY`), and refreshes the
     * top bar without blind-dialing.
     */
    fun onNetworkLost() {
        if (destroyed) return
        eventSeq += 1L
        cancelPendingDebounce()
        hooks.cancelP2pWakeupSync()
        hooks.clearLatencySamples()
        hooks.clearActivePeer()
        if (hooks.isSensitiveInput()) {
            pendingNetworkRebind = true
            return
        }
        if (hooks.isLocalOnlyMode()) {
            pendingNetworkRebind = true
            if (hooks.isInputViewVisible()) {
                hooks.refreshTopBar()
            }
            return
        }
        val capturedSeq = eventSeq
        pendingNetworkRebind = false
        if (hooks.isInputViewVisible()) {
            hooks.refreshTopBar()
        }
        hooks.runNotifyNetworkChangedAsync { executed ->
            if (destroyed) return@runNotifyNetworkChangedAsync
            if (!executed || hooks.isSensitiveInput() || hooks.isLocalOnlyMode()) {
                pendingNetworkRebind = true
                return@runNotifyNetworkChangedAsync
            }
            if (capturedSeq != eventSeq) return@runNotifyNetworkChangedAsync
            if (hooks.isInputViewVisible()) {
                hooks.refreshTopBar()
            }
        }
    }

    /**
     * `SAFE-001`: called synchronously on the UI thread when entering a password or incognito
     * editor. Cancels any pending network debounce and aborts any in-flight multi-second P2P dial
     * lock-free so `sleepP2p()` is never delayed behind a stalled dial on the single-threaded P2P
     * executor.
     */
    fun onSensitiveCutoff() {
        if (destroyed) return
        eventSeq += 1L
        if (cancelPendingDebounce()) {
            pendingNetworkRebind = true
        }
        hooks.cancelP2pWakeupSync()
        hooks.clearLatencySamples()
        hooks.clearActivePeer()
    }

    /**
     * Called synchronously on the UI thread when switching into `RunMode.LOCAL_ONLY`.
     */
    fun onLocalOnlyModeEntered() {
        if (destroyed) return
        eventSeq += 1L
        if (cancelPendingDebounce()) {
            pendingNetworkRebind = true
        }
        hooks.cancelP2pWakeupSync()
        hooks.clearLatencySamples()
        hooks.clearActivePeer()
    }

    /**
     * Called when the soft keyboard hides (`onFinishInputView`) or enters idle sleep.
     */
    fun onInputViewHidden() {
        if (destroyed) return
        eventSeq += 1L
        if (cancelPendingDebounce()) {
            pendingNetworkRebind = true
        }
    }

    /**
     * Called from `InputMethodService.onDestroy()` before shutting down executors.
     * Terminal state: all subsequent callbacks become strict no-ops so late Binder
     * `ConnectivityManager.NetworkCallback` posts cannot revive timers or touch global state.
     */
    fun onDestroy() {
        if (destroyed) return
        destroyed = true
        eventSeq += 1L
        cancelPendingDebounce()
        pendingNetworkRebind = false
        hooks.cancelP2pWakeupSync()
    }

    /**
     * Returns `true` (and clears the flag) if a network change occurred while suppressed (e.g.
     * password field, `LOCAL_ONLY`, or hidden keyboard) so the caller can run
     * `notifyNetworkChanged()` before its next `wakeupPeer()`.
     */
    fun consumePendingRebind(): Boolean {
        if (destroyed || !pendingNetworkRebind) return false
        pendingNetworkRebind = false
        return true
    }

    /**
     * Restores the pending rebind flag when a deferred `notifyNetworkChanged()` could not execute
     * on the background executor (e.g. a concurrent transition into `SAFE-001` or `LOCAL_ONLY`).
     */
    fun markPendingRebind() {
        if (destroyed) return
        pendingNetworkRebind = true
    }

    private fun executeDebouncedReconnect() {
        if (destroyed) return
        hooks.clearLatencySamples()
        hooks.clearActivePeer()
        if (hooks.isSensitiveInput()) {
            pendingNetworkRebind = true
            return
        }
        if (hooks.isLocalOnlyMode()) {
            pendingNetworkRebind = true
            if (hooks.isInputViewVisible()) {
                hooks.refreshTopBar()
            }
            return
        }
        val capturedEpoch = hooks.currentEpoch()
        val capturedSeq = eventSeq
        pendingNetworkRebind = false
        if (hooks.isInputViewVisible()) {
            hooks.refreshTopBar()
        }
        hooks.cancelP2pWakeupSync()
        hooks.runNotifyNetworkChangedAsync { executed ->
            if (destroyed) return@runNotifyNetworkChangedAsync
            if (!executed || hooks.isSensitiveInput() || hooks.isLocalOnlyMode()) {
                pendingNetworkRebind = true
                return@runNotifyNetworkChangedAsync
            }
            if (capturedSeq != eventSeq) return@runNotifyNetworkChangedAsync
            if (capturedEpoch == hooks.currentEpoch() &&
                hooks.isInputViewVisible() &&
                hooks.hasConfiguredPeer()
            ) {
                hooks.refreshTopBar()
                hooks.triggerLazyPeerWakeup()
            } else if (hooks.isInputViewVisible()) {
                hooks.refreshTopBar()
            }
        }
    }

    private fun cancelPendingDebounce(): Boolean {
        val current = pendingDebounce ?: return false
        pendingDebounce = null
        scheduler.removeCallbacks(current)
        return true
    }

    companion object {
        const val NETWORK_RECONNECT_DEBOUNCE_MS = 350L
    }
}
