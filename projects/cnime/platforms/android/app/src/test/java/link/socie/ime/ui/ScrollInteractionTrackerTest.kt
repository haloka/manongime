package link.socie.ime.ui

import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertTrue
import org.junit.Test

class ScrollInteractionTrackerTest {

    /**
     * FIFO virtual main-Looper queue matching Android's `MessageQueue` / `Handler` ordering:
     * messages scheduled at the same timestamp execute strictly in enqueue order.
     */
    private class FakeLooper {
        private data class Entry(val runAtMs: Long, val seq: Long, val runnable: Runnable)

        private val queue = ArrayList<Entry>()
        private var nextSeq = 0L
        var nowMs: Long = 0L
            private set
        var lastDelayMs: Long = -1L
            private set

        val pendingCount: Int
            get() = queue.size

        fun post(runnable: Runnable) = schedule(0L, runnable)

        fun schedule(delayMs: Long, runnable: Runnable) {
            lastDelayMs = delayMs
            val runAt = nowMs + delayMs.coerceAtLeast(0L)
            queue.add(Entry(runAt, nextSeq++, runnable))
        }

        fun cancel(runnable: Runnable) {
            queue.removeAll { it.runnable === runnable }
        }

        fun drainReady() {
            while (true) {
                val next = queue
                    .filter { it.runAtMs <= nowMs }
                    .minWithOrNull(compareBy<Entry> { it.runAtMs }.thenBy { it.seq })
                    ?: return
                queue.remove(next)
                next.runnable.run()
            }
        }

        fun advanceBy(deltaMs: Long) {
            nowMs += deltaMs
            drainReady()
        }
    }

    @Test
    fun simpleTapActivatesLockAndFlushesAfterZeroDelayPost() {
        val looper = FakeLooper()
        var ended = 0
        val tracker = ScrollInteractionTracker(looper::schedule, looper::cancel, { ended += 1 })

        assertFalse(tracker.isActive)
        tracker.onTouchDown()
        assertTrue(tracker.isActive)
        tracker.onTouchUpOrCancel()
        // Lock stays active across the 0ms post boundary so queued clicks see stable candidates.
        assertTrue(tracker.isActive)
        assertEquals(0, ended)
        assertEquals(0L, looper.lastDelayMs)

        looper.drainReady()
        assertFalse(tracker.isActive)
        assertEquals(1, ended)
    }

    @Test
    fun touchUpDefersEndStrictlyAfterPostedPerformClick() {
        val looper = FakeLooper()
        val events = ArrayList<String>()
        var displayed = listOf("喜欢深色调", "喜欢神色调", "习惯深色调")
        var pendingRerank: List<String>? = null

        lateinit var tracker: ScrollInteractionTracker
        tracker = ScrollInteractionTracker(
            scheduleDelayed = looper::schedule,
            cancelScheduled = looper::cancel,
            onInteractionEnded = {
                events += "ended"
                val pending = pendingRerank
                if (pending != null && !tracker.isActive) {
                    pendingRerank = null
                    displayed = pending
                }
            },
        )

        fun onPcRerankArrived(reranked: List<String>) {
            if (tracker.isActive) {
                pendingRerank = reranked
            } else {
                pendingRerank = null
                displayed = reranked
            }
        }

        // User presses down on chip #2 ("习惯深色调").
        tracker.onTouchDown()
        assertTrue(tracker.isActive)

        // PC rerank arrives mid-press and shrinks the list via cliff pruning (index 2 disappears).
        onPcRerankArrived(listOf("喜欢深色调", "喜欢浅色调"))
        assertEquals(listOf("喜欢深色调", "喜欢神色调", "习惯深色调"), displayed)

        // ACTION_UP: TextView.onTouchEvent posts mPerformClick inside super.dispatchTouchEvent,
        // then TrackingHorizontalScrollView.finally invokes tracker.onTouchUpOrCancel().
        looper.post {
            assertTrue("lock must remain active while queued click executes", tracker.isActive)
            val picked = displayed.getOrNull(2)
            events += "click:$picked"
            // Committing a candidate cancels/clears any deferred rerank.
            pendingRerank = null
        }
        tracker.onTouchUpOrCancel()

        // Immediately after dispatchTouchEvent(ACTION_UP), lock is still active and chips unchanged.
        assertTrue(tracker.isActive)
        assertEquals(listOf("喜欢深色调", "喜欢神色调", "习惯深色调"), displayed)

        // Even a late PC rerank arriving after ACTION_UP and before mPerformClick must still defer.
        onPcRerankArrived(listOf("喜欢深色调", "希环深色调"))
        assertEquals(listOf("喜欢深色调", "喜欢神色调", "习惯深色调"), displayed)

        // Main Looper drains FIFO: mPerformClick runs strictly BEFORE onInteractionEnded.
        looper.drainReady()
        assertEquals(listOf("click:习惯深色调", "ended"), events)
        assertFalse(tracker.isActive)
        assertEquals(listOf("喜欢深色调", "喜欢神色调", "习惯深色调"), displayed)
    }

    @Test
    fun touchUpWithoutClickFlushesDeferredRerankOnNextLooperTick() {
        val looper = FakeLooper()
        var displayed = listOf("喜欢深色调", "喜欢神色调")
        var pendingRerank: List<String>? = null
        var ended = 0

        lateinit var tracker: ScrollInteractionTracker
        tracker = ScrollInteractionTracker(
            scheduleDelayed = looper::schedule,
            cancelScheduled = looper::cancel,
            onInteractionEnded = {
                ended += 1
                val pending = pendingRerank
                if (pending != null && !tracker.isActive) {
                    pendingRerank = null
                    displayed = pending
                }
            },
        )

        tracker.onTouchDown()
        pendingRerank = listOf("喜欢深色调", "习惯深色调")
        tracker.onTouchUpOrCancel()
        assertTrue(tracker.isActive)
        assertEquals(0, ended)

        looper.drainReady()
        assertFalse(tracker.isActive)
        assertEquals(1, ended)
        assertEquals(listOf("喜欢深色调", "习惯深色调"), displayed)
    }

    @Test
    fun subsequentTouchDownCancelsPendingTouchUpEnd() {
        val looper = FakeLooper()
        var ended = 0
        val tracker = ScrollInteractionTracker(looper::schedule, looper::cancel, { ended += 1 })

        tracker.onTouchDown()
        tracker.onTouchUpOrCancel()
        assertTrue(tracker.isActive)
        assertEquals(1, looper.pendingCount)

        // Rapid follow-up ACTION_DOWN arrives before the 0ms release runnable executes.
        tracker.onTouchDown()
        assertTrue(tracker.isActive)
        assertEquals(0, looper.pendingCount)

        looper.drainReady()
        assertTrue(tracker.isActive)
        assertEquals(0, ended)

        tracker.onTouchUpOrCancel()
        looper.drainReady()
        assertFalse(tracker.isActive)
        assertEquals(1, ended)
    }

    @Test
    fun scrollChangedAfterTouchUpCancelsPendingTouchUpEndAndExtendsLock() {
        val looper = FakeLooper()
        var ended = 0
        val tracker = ScrollInteractionTracker(looper::schedule, looper::cancel, { ended += 1 })

        tracker.onTouchDown()
        tracker.onTouchUpOrCancel()
        assertTrue(tracker.isActive)
        assertEquals(0L, looper.lastDelayMs)

        // A scroll frame arrives before the 0ms release runs: must switch to fling settle lock.
        tracker.onScrollChanged(scrollDeltaNonZero = true)
        assertEquals(ScrollInteractionTracker.DEFAULT_SETTLE_DELAY_MS, looper.lastDelayMs)

        looper.drainReady()
        assertTrue(tracker.isActive)
        assertEquals(0, ended)

        looper.advanceBy(ScrollInteractionTracker.DEFAULT_SETTLE_DELAY_MS)
        assertFalse(tracker.isActive)
        assertEquals(1, ended)
    }

    @Test
    fun flingStaysLockedUntilSettleTimerFires() {
        val looper = FakeLooper()
        var ended = 0
        val tracker = ScrollInteractionTracker(looper::schedule, looper::cancel, { ended += 1 })

        tracker.onTouchDown()
        tracker.onScrollChanged(scrollDeltaNonZero = true)
        tracker.onTouchUpOrCancel()
        // Finger lifted, but fling is still active until settle timer fires.
        assertTrue(tracker.isActive)
        assertEquals(0, ended)
        assertEquals(ScrollInteractionTracker.DEFAULT_SETTLE_DELAY_MS, looper.lastDelayMs)

        // Additional fling frames keep extending the lock.
        looper.advanceBy(100L)
        tracker.onScrollChanged(scrollDeltaNonZero = true)
        looper.advanceBy(100L)
        assertTrue(tracker.isActive)
        assertEquals(0, ended)

        // Once deceleration settles, lock clears and deferred PC reranks flush once.
        looper.advanceBy(ScrollInteractionTracker.DEFAULT_SETTLE_DELAY_MS - 100L)
        assertFalse(tracker.isActive)
        assertEquals(1, ended)
    }

    @Test
    fun catchingActiveFlingWithTapNeverStrandsFlingingState() {
        val looper = FakeLooper()
        var ended = 0
        val tracker = ScrollInteractionTracker(looper::schedule, looper::cancel, { ended += 1 })

        // Start a fling: finger lifts while scroll is decelerating.
        tracker.onTouchDown()
        tracker.onScrollChanged(scrollDeltaNonZero = true)
        tracker.onTouchUpOrCancel()
        assertTrue(tracker.isActive)
        assertEquals(1, looper.pendingCount)

        // User taps the strip mid-fling to stop deceleration without dragging further.
        tracker.onTouchDown()
        assertTrue(tracker.isActive)
        assertEquals(0, looper.pendingCount)

        // Finger lifts without any intervening onScrollChanged: MUST release lock & notify after 0ms post!
        tracker.onTouchUpOrCancel()
        assertTrue(tracker.isActive)
        assertEquals(0, ended)

        looper.drainReady()
        assertFalse(tracker.isActive)
        assertEquals(1, ended)
    }

    @Test
    fun holdingFingerStillPastSettleDelayStaysLockedUntilFingerLifts() {
        val looper = FakeLooper()
        var ended = 0
        val tracker = ScrollInteractionTracker(looper::schedule, looper::cancel, { ended += 1 })

        tracker.onTouchDown()
        tracker.onScrollChanged(scrollDeltaNonZero = true)
        // User pauses finger on screen past 180 ms: settle timer fires, but touching is still true.
        looper.advanceBy(ScrollInteractionTracker.DEFAULT_SETTLE_DELAY_MS)
        assertTrue(tracker.isActive)
        assertEquals(0, ended)

        // Only after finger actually lifts and queued click turn passes does interaction end.
        tracker.onTouchUpOrCancel()
        assertTrue(tracker.isActive)
        assertEquals(0, ended)

        looper.drainReady()
        assertFalse(tracker.isActive)
        assertEquals(1, ended)
    }

    @Test
    fun programmaticScrollSuppressesFlingLockAndCancelsPendingRelease() {
        val looper = FakeLooper()
        var ended = 0
        val tracker = ScrollInteractionTracker(looper::schedule, looper::cancel, { ended += 1 })

        tracker.onTouchDown()
        tracker.onScrollChanged(scrollDeltaNonZero = true)
        tracker.onTouchUpOrCancel()
        assertTrue(tracker.isActive)

        tracker.runProgrammaticScroll {
            tracker.onScrollChanged(scrollDeltaNonZero = true)
        }
        assertFalse(tracker.isActive)
        assertEquals(0, looper.pendingCount)
        assertEquals(0, ended)

        // Also cancels a pending 0ms touch-up release (e.g., new keystroke resets scroll).
        tracker.onTouchDown()
        tracker.onTouchUpOrCancel()
        assertTrue(tracker.isActive)
        assertEquals(1, looper.pendingCount)

        tracker.runProgrammaticScroll {
            tracker.onScrollChanged(scrollDeltaNonZero = true)
        }
        assertFalse(tracker.isActive)
        assertEquals(0, looper.pendingCount)
        looper.drainReady()
        assertEquals(0, ended)
    }

    @Test
    fun resetAndStrayCancelNeverFireSpuriousEndCallbacks() {
        val looper = FakeLooper()
        var ended = 0
        val tracker = ScrollInteractionTracker(looper::schedule, looper::cancel, { ended += 1 })

        // Stray ACTION_CANCEL without prior ACTION_DOWN is a no-op.
        tracker.onTouchUpOrCancel()
        assertFalse(tracker.isActive)
        assertEquals(0, looper.pendingCount)
        looper.drainReady()
        assertEquals(0, ended)

        // Reset during active fling cancels settle timer.
        tracker.onTouchDown()
        tracker.onScrollChanged(scrollDeltaNonZero = true)
        tracker.reset()
        assertFalse(tracker.isActive)
        assertEquals(0, looper.pendingCount)
        looper.advanceBy(ScrollInteractionTracker.DEFAULT_SETTLE_DELAY_MS)
        assertEquals(0, ended)

        // Reset during pending 0ms touch-up end (e.g., click cleared composition & switched mode).
        tracker.onTouchDown()
        tracker.onTouchUpOrCancel()
        assertTrue(tracker.isActive)
        assertEquals(1, looper.pendingCount)
        tracker.reset()
        assertFalse(tracker.isActive)
        assertEquals(0, looper.pendingCount)
        looper.drainReady()
        assertEquals(0, ended)
    }
}
