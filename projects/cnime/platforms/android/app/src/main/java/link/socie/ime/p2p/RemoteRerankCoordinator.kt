package link.socie.ime.p2p

import java.util.concurrent.atomic.AtomicLong
import uniffi.ime_ffi.InputFieldClass

/**
 * Coordinates debounced, latest-only, circuit-broken remote PC candidate reranking without
 * touching Android View APIs so every timing, filtering, hysteresis, and `SAFE-001` invariant
 * is exhaustively verifiable on the JVM.
 *
 * All public methods except [currentGeneration] / [nextGeneration] are expected to be invoked on
 * the UI thread (or a single serialized thread in unit tests).
 */
class RemoteRerankCoordinator(
    private val scheduler: DebounceScheduler,
    private val clock: Clock,
    private val hooks: Hooks,
    private val debounceMs: Long = DEBOUNCE_MS,
    private val cooldownMs: Long = CIRCUIT_BREAKER_COOLDOWN_MS,
    private val timeoutMs: UInt = DEFAULT_TIMEOUT_MS,
) {

    interface DebounceScheduler {
        fun postDelayed(delayMs: Long, runnable: Runnable)
        fun removeCallbacks(runnable: Runnable)
    }

    fun interface Clock {
        fun elapsedRealtime(): Long
    }

    enum class LinkDegradeState {
        HEALTHY,
        OFFLINE,
        BACKOFF,
    }

    data class CandidateInput(
        val text: String,
        val pinyin: String,
        val consumed: Int,
        val isTailCompletion: Boolean = false,
        val baseScore: Float? = null,
    )

    data class RerankPlan(
        val targetConsumed: Int,
        val normalizedPinyin: String,
        val localCandidates: List<String>,
        val baseScores: List<Float>,
    )

    data class RerankRequest(
        val epoch: ULong,
        val generation: ULong,
        val inputClass: InputFieldClass,
        val normalizedPinyin: String,
        val leftContext: String,
        val targetConsumed: Int,
        val localCandidates: List<String>,
        val baseScores: List<Float>,
        val allowTop1Replace: Boolean,
        val timeoutMs: UInt,
    )

    data class RerankCandidateResult(
        val text: String,
        val fromRemote: Boolean,
        val isLowConfidence: Boolean = false,
    )

    data class RerankResponse(
        val usedRemote: Boolean,
        val lockedFirst: Boolean,
        val candidates: List<RerankCandidateResult>,
        val elapsedMs: Long,
        val timedOut: Boolean = false,
        val peerConnected: Boolean = true,
    )

    interface Hooks {
        fun isSensitiveInput(): Boolean
        fun isLocalOnlyMode(): Boolean
        fun isPeerReady(): Boolean
        fun hasActivePeer(): Boolean
        fun currentEpoch(): ULong
        fun currentInputClass(): InputFieldClass
        fun cancelRemoteRerankSync()
        fun executeRerankAsync(request: RerankRequest, onResultOnMain: (RerankResponse?) -> Unit)
        fun onRemoteRerankApplied(request: RerankRequest, response: RerankResponse)
        fun onPeerOffline()
        fun onRemoteBackoff(consecutiveTimeouts: Int)
        fun triggerDriftReelectAsync()
    }

    private val generationCounter = AtomicLong(0L)
    private var pendingDebounce: Runnable? = null
    private var destroyed: Boolean = false

    var consecutiveTimeouts: Int = 0
        private set

    var cooldownUntilMs: Long = 0L
        private set

    var degradeState: LinkDegradeState = LinkDegradeState.HEALTHY
        private set

    val hasPendingDebounce: Boolean
        get() = pendingDebounce != null

    val isDestroyed: Boolean
        get() = destroyed

    /** Remaining milliseconds in circuit-breaker backoff (0 when healthy or expired). */
    fun backoffRemainingMs(nowMs: Long = clock.elapsedRealtime()): Long =
        if (degradeState == LinkDegradeState.BACKOFF) (cooldownUntilMs - nowMs).coerceAtLeast(0L) else 0L

    /** Thread-safe monotonic generation allocator (replaces UI-thread FFI mutex lock). */
    fun nextGeneration(): ULong = generationCounter.incrementAndGet().toULong()

    /** Thread-safe read of the latest active generation for background latest-only guards. */
    fun currentGeneration(): ULong = generationCounter.get().toULong()

    /**
     * Cancels any queued 25 ms debounce task and immediately wakes/aborts any in-flight remote
     * rerank wait lock-free.
     */
    fun cancelPendingAndInFlight() {
        cancelPendingDebounce()
        hooks.cancelRemoteRerankSync()
    }

    /** Called when a peer link becomes healthy/connected (clears backoff and timeout counters). */
    fun onPeerConnected() {
        if (destroyed) return
        consecutiveTimeouts = 0
        cooldownUntilMs = 0L
        degradeState = LinkDegradeState.HEALTHY
    }

    /** Called when the active peer disconnects or network drops. */
    fun onPeerDisconnected() {
        if (destroyed) return
        cancelPendingAndInFlight()
        consecutiveTimeouts = 0
        cooldownUntilMs = 0L
        degradeState = LinkDegradeState.OFFLINE
    }

    /**
     * Marks the peer offline immediately (e.g. when a rerank or next-word call observes the
     * underlying connection is dead), resetting timeout/cooldown counters and notifying the UI via
     * [Hooks.onPeerOffline] so the top bar never remains stuck in a stale `HEALTHY` state.
     */
    fun markPeerOffline() {
        if (destroyed || hooks.isSensitiveInput()) return
        cancelPendingDebounce()
        consecutiveTimeouts = 0
        cooldownUntilMs = 0L
        degradeState = LinkDegradeState.OFFLINE
        hooks.onPeerOffline()
    }

    /**
     * Returns `true` iff a remote P2P request (candidate rerank or next-word rerank) is currently
     * permitted: not destroyed, not sensitive (`SAFE-001`), not `LOCAL_ONLY`, configured peer ready,
     * active peer connected, and outside any circuit-breaker cooldown window.
     */
    fun canDispatchRemote(nowMs: Long = clock.elapsedRealtime()): Boolean {
        if (destroyed) return false
        if (hooks.isSensitiveInput() || hooks.isLocalOnlyMode() || !hooks.isPeerReady()) return false
        if (!hooks.hasActivePeer()) return false
        return nowMs >= cooldownUntilMs
    }

    /**
     * Schedules a debounced, latest-only remote rerank for the exact same-span candidates in
     * [words] (never including `isTailCompletion` predictions or local extras).
     *
     * Returns `true` if a debounced dispatch was armed, `false` if gated out.
     */
    fun schedule(
        epoch: ULong,
        generation: ULong,
        normalizedPinyin: String,
        leftContext: String,
        words: List<CandidateInput>,
    ): Boolean {
        if (destroyed) return false
        cancelPendingDebounce()
        hooks.cancelRemoteRerankSync()

        if (hooks.isSensitiveInput() || hooks.isLocalOnlyMode() || !hooks.isPeerReady()) {
            return false
        }
        if (!hooks.hasActivePeer()) {
            degradeState = LinkDegradeState.OFFLINE
            hooks.onPeerOffline()
            return false
        }
        val now = clock.elapsedRealtime()
        if (now < cooldownUntilMs) {
            degradeState = LinkDegradeState.BACKOFF
            return false
        }

        val plan = buildPlan(words, normalizedPinyin) ?: return false
        val request = RerankRequest(
            epoch = epoch,
            generation = generation,
            inputClass = hooks.currentInputClass(),
            normalizedPinyin = plan.normalizedPinyin,
            leftContext = leftContext,
            targetConsumed = plan.targetConsumed,
            localCandidates = plan.localCandidates,
            baseScores = plan.baseScores,
            allowTop1Replace = false,
            timeoutMs = timeoutMs,
        )

        val runnable = Runnable {
            pendingDebounce = null
            dispatchIfStillValid(request)
        }
        pendingDebounce = runnable
        scheduler.postDelayed(debounceMs, runnable)
        return true
    }

    private fun dispatchIfStillValid(request: RerankRequest) {
        if (destroyed) return
        if (request.epoch != hooks.currentEpoch() || request.generation != currentGeneration()) return
        if (hooks.isSensitiveInput() || hooks.isLocalOnlyMode() || !hooks.isPeerReady()) return
        if (!hooks.hasActivePeer()) {
            degradeState = LinkDegradeState.OFFLINE
            hooks.onPeerOffline()
            return
        }
        if (clock.elapsedRealtime() < cooldownUntilMs) {
            degradeState = LinkDegradeState.BACKOFF
            return
        }
        hooks.executeRerankAsync(request) { response ->
            onRerankResponse(request, response)
        }
    }

    private fun onRerankResponse(request: RerankRequest, response: RerankResponse?) {
        if (destroyed || hooks.isSensitiveInput()) return
        // Regardless of `timedOut` or whether a newer keystroke already bumped `generation`, a
        // confirmed dead connection (`!usedRemote && !peerConnected`) must immediately transition
        // to OFFLINE so the session never deadlocks on a stale green HEALTHY badge.
        if (response != null && !response.usedRemote && !response.peerConnected) {
            markPeerOffline()
            return
        }
        if (request.epoch != hooks.currentEpoch() || request.generation != currentGeneration()) {
            return
        }
        if (response != null && response.usedRemote) {
            consecutiveTimeouts = 0
            cooldownUntilMs = 0L
            degradeState = LinkDegradeState.HEALTHY
            hooks.onRemoteRerankApplied(request, response)
            return
        }
        if (!hooks.hasActivePeer()) {
            markPeerOffline()
            return
        }
        // Non-timeout local fallbacks (e.g. skipped overlong query, cancelled request, or
        // unconfigured/local skip) while peer is still connected must NEVER increment consecutive
        // timeouts or trip circuit breaker.
        if (response == null || !response.timedOut) {
            return
        }
        consecutiveTimeouts += 1
        if (consecutiveTimeouts < CONSECUTIVE_TIMEOUT_DEGRADE_THRESHOLD) {
            // Single-timeout hysteresis: preserve existing badge and avoid green <-> grey flicker.
            return
        }
        degradeState = LinkDegradeState.BACKOFF
        cooldownUntilMs = clock.elapsedRealtime() + cooldownMs
        hooks.onRemoteBackoff(consecutiveTimeouts)
        if (consecutiveTimeouts >= CONSECUTIVE_TIMEOUT_REELECT_THRESHOLD) {
            hooks.triggerDriftReelectAsync()
        }
    }

    fun onDestroy() {
        if (destroyed) return
        destroyed = true
        cancelPendingDebounce()
        hooks.cancelRemoteRerankSync()
    }

    private fun cancelPendingDebounce() {
        val current = pendingDebounce ?: return
        pendingDebounce = null
        scheduler.removeCallbacks(current)
    }

    companion object {
        const val DEBOUNCE_MS = 25L
        const val CONSECUTIVE_TIMEOUT_DEGRADE_THRESHOLD = 2
        const val CONSECUTIVE_TIMEOUT_REELECT_THRESHOLD = 3
        const val CIRCUIT_BREAKER_COOLDOWN_MS = 3_000L
        val DEFAULT_TIMEOUT_MS: UInt = 120u

        /**
         * Filters local non-extra candidates down to the exact same-span tier (`!isTailCompletion &&
         * consumed == targetConsumed`) required for stable PC reranking.
         */
        fun buildPlan(words: List<CandidateInput>, normalizedPinyin: String): RerankPlan? {
            val exactWords = words.filter { !it.isTailCompletion }
            val targetConsumed = exactWords.firstOrNull()?.consumed ?: return null
            val sameSpan = exactWords.filter { it.consumed == targetConsumed }
            if (sameSpan.size < 2) return null
            val effectivePinyin = if (targetConsumed > 0) {
                sameSpan.firstOrNull()?.pinyin?.takeIf { it.isNotEmpty() } ?: normalizedPinyin
            } else {
                normalizedPinyin
            }
            if (effectivePinyin.isEmpty()) return null
            val allScoresFinite = sameSpan.all { it.baseScore != null && it.baseScore.isFinite() }
            val baseScores = if (allScoresFinite) sameSpan.map { it.baseScore!! } else emptyList()
            return RerankPlan(
                targetConsumed = targetConsumed,
                normalizedPinyin = effectivePinyin,
                localCandidates = sameSpan.map { it.text },
                baseScores = baseScores,
            )
        }

        /**
         * Merges PC-reranked (and possibly soft-folded) same-span candidates back into
         * [currentWords] while preserving any stratified early prefixes (`#4/#5`) interleaved
         * between leading and trailing full-span candidates.
         *
         * Caps `splitAt` by the number of leading high-confidence candidates (`!isLowConfidence`)
         * so early prefixes are NEVER pushed behind soft-folded low-confidence items.
         */
        fun <T> mergeRerankedIntoStratified(
            currentWords: List<T>,
            reranked: List<T>,
            isSameSpan: (T) -> Boolean,
            isLowConfidence: (T) -> Boolean = { false },
        ): List<T> {
            val headCount = currentWords.takeWhile(isSameSpan).size
            val firstNonSameIdx = headCount
            val lastSameIdx = currentWords.indexOfLast(isSameSpan)
            if (headCount == 0 || lastSameIdx < firstNonSameIdx) {
                val remaining = currentWords.filterNot(isSameSpan)
                return reranked + remaining
            }
            // Stratified layout: [0..headCount) full sentences, interleaved early prefixes
            // [firstNonSameIdx..afterInterleaved), remaining full sentences up to lastSameIdx,
            // then trailing tail hints / remaining prefixes.
            val earlyPrefixes = ArrayList<T>()
            val trailingOther = ArrayList<T>()
            for (i in firstNonSameIdx until currentWords.size) {
                val item = currentWords[i]
                if (isSameSpan(item)) continue
                if (i < lastSameIdx) {
                    earlyPrefixes.add(item)
                } else {
                    trailingOther.add(item)
                }
            }
            if (earlyPrefixes.isEmpty()) {
                return reranked + trailingOther
            }
            val highConfidenceCount = if (reranked.isEmpty()) {
                0
            } else {
                reranked.takeWhile { !isLowConfidence(it) }.size.coerceAtLeast(1)
            }
            val splitAt = minOf(headCount, highConfidenceCount, reranked.size)
            val out = ArrayList<T>(reranked.size + earlyPrefixes.size + trailingOther.size)
            for (i in 0 until splitAt) out.add(reranked[i])
            out.addAll(earlyPrefixes)
            for (i in splitAt until reranked.size) out.add(reranked[i])
            out.addAll(trailingOther)
            return out
        }
    }
}
