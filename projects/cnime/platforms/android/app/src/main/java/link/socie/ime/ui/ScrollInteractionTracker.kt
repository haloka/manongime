package link.socie.ime.ui

/**
 * Pure-Kotlin touch/fling interaction lock shared by [TopBar] (collapsed horizontal candidate strip)
 * and [CandidatePanel] (expanded vertical candidate grid) so async PC candidate reranks defer cleanly
 * while the user is pressing, dragging, or flinging, never mutate chips ahead of a queued
 * `View.post(mPerformClick)` on `ACTION_UP`, and never strand `flinging = true` when a user taps
 * to catch an active fling mid-deceleration.
 */
internal class ScrollInteractionTracker(
    private val scheduleDelayed: (delayMs: Long, runnable: Runnable) -> Unit,
    private val cancelScheduled: (runnable: Runnable) -> Unit,
    private val onInteractionEnded: () -> Unit,
    private val settleDelayMs: Long = DEFAULT_SETTLE_DELAY_MS,
) {
    private var touching = false
    private var flinging = false
    private var pendingTouchUpEnd = false
    private var programmaticScroll = false

    private val flingSettleRunnable = Runnable {
        if (flinging) {
            flinging = false
            if (!touching && !pendingTouchUpEnd) {
                onInteractionEnded()
            }
        }
    }

    private val touchUpEndRunnable = Runnable {
        if (pendingTouchUpEnd) {
            pendingTouchUpEnd = false
            if (!touching && !flinging) {
                onInteractionEnded()
            }
        }
    }

    val isActive: Boolean
        get() = touching || flinging || pendingTouchUpEnd

    fun onTouchDown() {
        touching = true
        // Clear any prior fling or deferred touch-up release alongside cancelling their callbacks
        // so tapping to catch a decelerating fling never leaves `flinging = true` stranded and a
        // rapid follow-up tap never fires a stale end callback mid-press.
        flinging = false
        pendingTouchUpEnd = false
        cancelScheduled(flingSettleRunnable)
        cancelScheduled(touchUpEndRunnable)
    }

    fun onTouchUpOrCancel() {
        val wasTouching = touching
        touching = false
        if (wasTouching && !flinging) {
            // Defer lock release to a 0ms message on the main Looper so any `View.post(mPerformClick)`
            // enqueued during `super.dispatchTouchEvent(ACTION_UP)` executes strictly before deferred
            // PC reranks can overwrite `candidates` or rebind chips.
            pendingTouchUpEnd = true
            cancelScheduled(touchUpEndRunnable)
            scheduleDelayed(0L, touchUpEndRunnable)
        }
    }

    fun onScrollChanged(scrollDeltaNonZero: Boolean) {
        if (!programmaticScroll && scrollDeltaNonZero) {
            flinging = true
            pendingTouchUpEnd = false
            cancelScheduled(touchUpEndRunnable)
            cancelScheduled(flingSettleRunnable)
            scheduleDelayed(settleDelayMs, flingSettleRunnable)
        }
    }

    fun runProgrammaticScroll(scrollBlock: () -> Unit) {
        cancelScheduled(flingSettleRunnable)
        cancelScheduled(touchUpEndRunnable)
        flinging = false
        pendingTouchUpEnd = false
        programmaticScroll = true
        try {
            scrollBlock()
        } finally {
            programmaticScroll = false
        }
    }

    fun reset() {
        cancelScheduled(flingSettleRunnable)
        cancelScheduled(touchUpEndRunnable)
        touching = false
        flinging = false
        pendingTouchUpEnd = false
    }

    companion object {
        const val DEFAULT_SETTLE_DELAY_MS = 180L
    }
}
