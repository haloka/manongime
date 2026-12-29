package link.socie.ime.p2p

import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNotNull
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Test
import uniffi.ime_ffi.InputFieldClass

class RemoteRerankCoordinatorTest {

    private class FakeScheduler : RemoteRerankCoordinator.DebounceScheduler {
        private data class Task(val runAtMs: Long, val runnable: Runnable)

        var nowMs: Long = 1_000L
        private val queue = ArrayList<Task>()

        override fun postDelayed(delayMs: Long, runnable: Runnable) {
            queue.add(Task(nowMs + delayMs, runnable))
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

    private class FakeHooks : RemoteRerankCoordinator.Hooks {
        var sensitiveInput = false
        var localOnlyMode = false
        var peerReady = true
        var activePeer = true
        var epoch: ULong = 1uL
        var inputClass: InputFieldClass = InputFieldClass.NORMAL

        var cancelCalls = 0
        var offlineCalls = 0
        var backoffCalls = 0
        var driftReelectCalls = 0
        val dispatched = ArrayList<RemoteRerankCoordinator.RerankRequest>()
        val applied = ArrayList<Pair<RemoteRerankCoordinator.RerankRequest, RemoteRerankCoordinator.RerankResponse>>()
        private val pendingCallbacks = ArrayDeque<(RemoteRerankCoordinator.RerankResponse?) -> Unit>()

        override fun isSensitiveInput(): Boolean = sensitiveInput
        override fun isLocalOnlyMode(): Boolean = localOnlyMode
        override fun isPeerReady(): Boolean = peerReady
        override fun hasActivePeer(): Boolean = activePeer
        override fun currentEpoch(): ULong = epoch
        override fun currentInputClass(): InputFieldClass = inputClass

        override fun cancelRemoteRerankSync() {
            cancelCalls += 1
        }

        override fun executeRerankAsync(
            request: RemoteRerankCoordinator.RerankRequest,
            onResultOnMain: (RemoteRerankCoordinator.RerankResponse?) -> Unit,
        ) {
            dispatched.add(request)
            pendingCallbacks.addLast(onResultOnMain)
        }

        override fun onRemoteRerankApplied(
            request: RemoteRerankCoordinator.RerankRequest,
            response: RemoteRerankCoordinator.RerankResponse,
        ) {
            applied.add(request to response)
        }

        override fun onPeerOffline() {
            offlineCalls += 1
        }

        override fun onRemoteBackoff(consecutiveTimeouts: Int) {
            backoffCalls += 1
        }

        override fun triggerDriftReelectAsync() {
            driftReelectCalls += 1
        }

        fun completeNext(response: RemoteRerankCoordinator.RerankResponse?): Boolean {
            val cb = pendingCallbacks.removeFirstOrNull() ?: return false
            cb(response)
            return true
        }
    }

    private fun sampleExactWords() = listOf(
        RemoteRerankCoordinator.CandidateInput("去理发", "qu li fa", consumed = 0, isTailCompletion = false, baseScore = -2.1f),
        RemoteRerankCoordinator.CandidateInput("区立法", "qu li fa", consumed = 0, isTailCompletion = false, baseScore = -2.6f),
        RemoteRerankCoordinator.CandidateInput("普及到", "pu ji dao", consumed = 0, isTailCompletion = true, baseScore = -1.9f),
        RemoteRerankCoordinator.CandidateInput("去", "qu", consumed = 2, isTailCompletion = false, baseScore = -1.0f),
    )

    @Test
    fun offlinePeerSendsZeroRequestsAndNeverTriggersTimeoutBackoff() {
        val scheduler = FakeScheduler()
        val hooks = FakeHooks().apply { activePeer = false }
        val coord = RemoteRerankCoordinator(scheduler, { scheduler.nowMs }, hooks)

        val gen = coord.nextGeneration()
        val armed = coord.schedule(1uL, gen, "qu li fa", "", sampleExactWords())
        assertFalse(armed)
        assertEquals(0, scheduler.pendingCount())
        assertEquals(0, hooks.dispatched.size)
        assertEquals(1, hooks.offlineCalls)
        assertEquals(0, hooks.backoffCalls)
        assertEquals(0, hooks.driftReelectCalls)
        assertEquals(RemoteRerankCoordinator.LinkDegradeState.OFFLINE, coord.degradeState)

        scheduler.advanceBy(100L)
        assertEquals(0, hooks.dispatched.size)
    }

    @Test
    fun safe001AndLocalOnlyBlockAllRemoteRerankWork() {
        val scheduler = FakeScheduler()
        val hooks = FakeHooks().apply { sensitiveInput = true }
        val coord = RemoteRerankCoordinator(scheduler, { scheduler.nowMs }, hooks)

        val gen1 = coord.nextGeneration()
        assertFalse(coord.schedule(1uL, gen1, "ni hao", "", sampleExactWords()))
        assertEquals(0, hooks.dispatched.size)
        assertEquals(0, hooks.offlineCalls)

        hooks.sensitiveInput = false
        hooks.localOnlyMode = true
        val gen2 = coord.nextGeneration()
        assertFalse(coord.schedule(1uL, gen2, "ni hao", "", sampleExactWords()))
        assertEquals(0, hooks.dispatched.size)
        assertEquals(0, hooks.offlineCalls)
    }

    @Test
    fun buildPlanExcludesTailCompletionAndOtherSpansAndPassesRealBaseScores() {
        val plan = RemoteRerankCoordinator.buildPlan(sampleExactWords(), "qu li fa")
        assertNotNull(plan)
        assertEquals(0, plan!!.targetConsumed)
        assertEquals(listOf("去理发", "区立法"), plan.localCandidates)
        assertEquals(listOf(-2.1f, -2.6f), plan.baseScores)

        // Only 1 exact candidate + 2 tail completions -> must NOT send rerank.
        val singleExact = listOf(
            RemoteRerankCoordinator.CandidateInput("去理发", "qu li fa", consumed = 0, isTailCompletion = false, baseScore = -2.1f),
            RemoteRerankCoordinator.CandidateInput("普及到", "pu ji dao", consumed = 0, isTailCompletion = true, baseScore = -1.9f),
            RemoteRerankCoordinator.CandidateInput("普吉岛", "pu ji dao", consumed = 0, isTailCompletion = true, baseScore = -2.0f),
        )
        assertNull(RemoteRerankCoordinator.buildPlan(singleExact, "qu li fa"))

        // Missing or non-finite score -> gracefully falls back to empty baseScores.
        val nonFinite = listOf(
            RemoteRerankCoordinator.CandidateInput("去理发", "qu li fa", consumed = 0, isTailCompletion = false, baseScore = Float.NaN),
            RemoteRerankCoordinator.CandidateInput("区立法", "qu li fa", consumed = 0, isTailCompletion = false, baseScore = -2.6f),
        )
        val fallbackPlan = RemoteRerankCoordinator.buildPlan(nonFinite, "qu li fa")
        assertNotNull(fallbackPlan)
        assertTrue(fallbackPlan!!.baseScores.isEmpty())
    }

    @Test
    fun debounceCoalescesRapidKeystrokesToLatestGenerationAndLocksTop1() {
        val scheduler = FakeScheduler()
        val hooks = FakeHooks()
        val coord = RemoteRerankCoordinator(scheduler, { scheduler.nowMs }, hooks)

        val g1 = coord.nextGeneration()
        assertTrue(coord.schedule(1uL, g1, "qu", "", sampleExactWords()))
        scheduler.advanceBy(10L)

        val g2 = coord.nextGeneration()
        assertTrue(coord.schedule(1uL, g2, "qu li", "", sampleExactWords()))
        scheduler.advanceBy(10L)

        val g3 = coord.nextGeneration()
        assertTrue(coord.schedule(1uL, g3, "qu li fa", "今天", sampleExactWords()))

        // Still before 25 ms after g3: nothing dispatched yet.
        scheduler.advanceBy(24L)
        assertEquals(0, hooks.dispatched.size)

        // At 25 ms after g3: only g3 dispatches, with allowTop1Replace = false and exact candidates only.
        scheduler.advanceBy(1L)
        assertEquals(1, hooks.dispatched.size)
        val req = hooks.dispatched[0]
        assertEquals(g3, req.generation)
        assertEquals(listOf("去理发", "区立法"), req.localCandidates)
        assertEquals(listOf(-2.1f, -2.6f), req.baseScores)
        assertFalse(req.allowTop1Replace)
        assertEquals(3, hooks.cancelCalls)

        // If a newer generation arrives before response returns, stale response is dropped.
        val g4 = coord.nextGeneration()
        assertTrue(g4 > g3)
        assertTrue(
            hooks.completeNext(
                RemoteRerankCoordinator.RerankResponse(
                    usedRemote = true,
                    lockedFirst = true,
                    candidates = listOf(
                        RemoteRerankCoordinator.RerankCandidateResult("去理发", false),
                        RemoteRerankCoordinator.RerankCandidateResult("区立法", true),
                    ),
                    elapsedMs = 22L,
                ),
            ),
        )
        assertEquals(0, hooks.applied.size)
    }

    @Test
    fun timeoutHysteresisCircuitBreakerAndRecoveryWorkDeterministically() {
        val scheduler = FakeScheduler()
        val hooks = FakeHooks()
        val coord = RemoteRerankCoordinator(scheduler, { scheduler.nowMs }, hooks)

        // 1st timeout (timedOut = true): hysteresis preserves healthy state (no grey backoff, no cooldown, no re-elect).
        val g1 = coord.nextGeneration()
        assertTrue(coord.schedule(1uL, g1, "qu li fa", "", sampleExactWords()))
        scheduler.advanceBy(RemoteRerankCoordinator.DEBOUNCE_MS)
        assertEquals(1, hooks.dispatched.size)
        assertTrue(hooks.completeNext(RemoteRerankCoordinator.RerankResponse(false, false, emptyList(), 121L, timedOut = true)))
        assertEquals(1, coord.consecutiveTimeouts)
        assertEquals(RemoteRerankCoordinator.LinkDegradeState.HEALTHY, coord.degradeState)
        assertEquals(0, hooks.backoffCalls)
        assertEquals(0, hooks.driftReelectCalls)
        assertTrue(coord.canDispatchRemote())

        // 2nd consecutive timeout (timedOut = true): degrades to BACKOFF and opens 3000 ms circuit-breaker cooldown.
        val g2 = coord.nextGeneration()
        assertTrue(coord.schedule(1uL, g2, "qu li fa", "", sampleExactWords()))
        scheduler.advanceBy(RemoteRerankCoordinator.DEBOUNCE_MS)
        assertEquals(2, hooks.dispatched.size)
        assertTrue(hooks.completeNext(RemoteRerankCoordinator.RerankResponse(false, false, emptyList(), 122L, timedOut = true)))
        assertEquals(2, coord.consecutiveTimeouts)
        assertEquals(RemoteRerankCoordinator.LinkDegradeState.BACKOFF, coord.degradeState)
        assertEquals(1, hooks.backoffCalls)
        assertEquals(0, hooks.driftReelectCalls)
        assertFalse(coord.canDispatchRemote())

        // During 3s cooldown: new keystrokes are skipped immediately and canDispatchRemote() stays false.
        scheduler.advanceBy(1_500L)
        assertFalse(coord.canDispatchRemote())
        val g3 = coord.nextGeneration()
        assertFalse(coord.schedule(1uL, g3, "qu li fa", "", sampleExactWords()))
        scheduler.advanceBy(1_499L)
        assertFalse(coord.canDispatchRemote())
        assertEquals(2, hooks.dispatched.size)

        // Cooldown expires at +3000 ms: probe request is allowed.
        scheduler.advanceBy(1L)
        assertTrue(coord.canDispatchRemote())
        val g4 = coord.nextGeneration()
        assertTrue(coord.schedule(1uL, g4, "qu li fa", "", sampleExactWords()))
        scheduler.advanceBy(RemoteRerankCoordinator.DEBOUNCE_MS)
        assertEquals(3, hooks.dispatched.size)

        // 3rd consecutive timeout triggers async drift re-elect and re-arms cooldown.
        assertTrue(hooks.completeNext(RemoteRerankCoordinator.RerankResponse(false, false, emptyList(), 123L, timedOut = true)))
        assertEquals(3, coord.consecutiveTimeouts)
        assertEquals(2, hooks.backoffCalls)
        assertEquals(1, hooks.driftReelectCalls)
        assertFalse(coord.canDispatchRemote())

        // After cooldown expires again, a successful probe resets timeouts & restores HEALTHY.
        scheduler.advanceBy(RemoteRerankCoordinator.CIRCUIT_BREAKER_COOLDOWN_MS)
        assertTrue(coord.canDispatchRemote())
        val g5 = coord.nextGeneration()
        assertTrue(coord.schedule(1uL, g5, "qu li fa", "", sampleExactWords()))
        scheduler.advanceBy(RemoteRerankCoordinator.DEBOUNCE_MS)
        assertEquals(4, hooks.dispatched.size)
        assertTrue(
            hooks.completeNext(
                RemoteRerankCoordinator.RerankResponse(
                    usedRemote = true,
                    lockedFirst = true,
                    candidates = listOf(
                        RemoteRerankCoordinator.RerankCandidateResult("去理发", false),
                        RemoteRerankCoordinator.RerankCandidateResult("区立法", true),
                    ),
                    elapsedMs = 18L,
                    timedOut = false,
                ),
            ),
        )
        assertEquals(0, coord.consecutiveTimeouts)
        assertEquals(RemoteRerankCoordinator.LinkDegradeState.HEALTHY, coord.degradeState)
        assertEquals(1, hooks.applied.size)
        assertTrue(coord.canDispatchRemote())
    }

    @Test
    fun nonTimeoutLocalFallbacksNeverIncrementTimeoutsOrTriggerBackoff() {
        val scheduler = FakeScheduler()
        val hooks = FakeHooks()
        val coord = RemoteRerankCoordinator(scheduler, { scheduler.nowMs }, hooks)

        // Repeated non-timeout fallbacks (e.g. overlong query skipped or cancelled on Rust side,
        // or null exception) must NEVER increment consecutiveTimeouts, open backoff, or drift re-elect.
        repeat(4) { i ->
            val g = coord.nextGeneration()
            assertTrue(coord.schedule(1uL, g, "qu li fa", "", sampleExactWords()))
            scheduler.advanceBy(RemoteRerankCoordinator.DEBOUNCE_MS)
            val resp = if (i == 3) {
                null
            } else {
                RemoteRerankCoordinator.RerankResponse(
                    usedRemote = false,
                    lockedFirst = false,
                    candidates = emptyList(),
                    elapsedMs = 2L,
                    timedOut = false,
                )
            }
            assertTrue(hooks.completeNext(resp))
            assertEquals(0, coord.consecutiveTimeouts)
            assertEquals(RemoteRerankCoordinator.LinkDegradeState.HEALTHY, coord.degradeState)
            assertEquals(0, hooks.backoffCalls)
            assertEquals(0, hooks.driftReelectCalls)
            assertTrue(coord.canDispatchRemote())
        }
    }

    @Test
    fun canDispatchRemoteRespectsOfflineSafe001LocalOnlyAndDestroy() {
        val scheduler = FakeScheduler()
        val hooks = FakeHooks()
        val coord = RemoteRerankCoordinator(scheduler, { scheduler.nowMs }, hooks)

        assertTrue(coord.canDispatchRemote())

        hooks.activePeer = false
        assertFalse(coord.canDispatchRemote())
        hooks.activePeer = true

        hooks.sensitiveInput = true
        assertFalse(coord.canDispatchRemote())
        hooks.sensitiveInput = false

        hooks.localOnlyMode = true
        assertFalse(coord.canDispatchRemote())
        hooks.localOnlyMode = false

        hooks.peerReady = false
        assertFalse(coord.canDispatchRemote())
        hooks.peerReady = true

        assertTrue(coord.canDispatchRemote())
        coord.onDestroy()
        assertFalse(coord.canDispatchRemote())
    }

    @Test
    fun firstFailureWithPeerDisconnectedTransitionsImmediatelyToOfflineEvenWhenTimedOutTrue() {
        val scheduler = FakeScheduler()
        val hooks = FakeHooks()
        val coord = RemoteRerankCoordinator(scheduler, { scheduler.nowMs }, hooks)

        val g1 = coord.nextGeneration()
        assertTrue(coord.schedule(1uL, g1, "qu li fa", "", sampleExactWords()))
        scheduler.advanceBy(RemoteRerankCoordinator.DEBOUNCE_MS)
        assertEquals(1, hooks.dispatched.size)

        // Mid-session PC disconnect: 1st send fails with timedOut = true AND peerConnected = false.
        // Must NEVER stall in HEALTHY with consecutiveTimeouts == 1; must immediately switch to OFFLINE.
        assertTrue(
            hooks.completeNext(
                RemoteRerankCoordinator.RerankResponse(
                    usedRemote = false,
                    lockedFirst = false,
                    candidates = emptyList(),
                    elapsedMs = 4L,
                    timedOut = true,
                    peerConnected = false,
                ),
            ),
        )
        assertEquals(RemoteRerankCoordinator.LinkDegradeState.OFFLINE, coord.degradeState)
        assertEquals(0, coord.consecutiveTimeouts)
        assertEquals(0L, coord.cooldownUntilMs)
        assertEquals(1, hooks.offlineCalls)
        assertEquals(0, hooks.backoffCalls)
        assertEquals(0, hooks.driftReelectCalls)
    }

    @Test
    fun nonTimeoutFailureWithPeerDisconnectedTransitionsImmediatelyToOfflineBreakingDeadlock() {
        val scheduler = FakeScheduler()
        val hooks = FakeHooks()
        val coord = RemoteRerankCoordinator(scheduler, { scheduler.nowMs }, hooks)

        // Case A: same-generation response with timedOut = false, peerConnected = false (e.g. conn == None).
        val g1 = coord.nextGeneration()
        assertTrue(coord.schedule(1uL, g1, "qu li fa", "", sampleExactWords()))
        scheduler.advanceBy(RemoteRerankCoordinator.DEBOUNCE_MS)
        assertTrue(
            hooks.completeNext(
                RemoteRerankCoordinator.RerankResponse(
                    usedRemote = false,
                    lockedFirst = false,
                    candidates = emptyList(),
                    elapsedMs = 1L,
                    timedOut = false,
                    peerConnected = false,
                ),
            ),
        )
        assertEquals(RemoteRerankCoordinator.LinkDegradeState.OFFLINE, coord.degradeState)
        assertEquals(0, coord.consecutiveTimeouts)
        assertEquals(1, hooks.offlineCalls)
        assertEquals(0, hooks.backoffCalls)

        // Case B: reconnect, then rapid typing advances generation while old in-flight call proves peer died.
        coord.onPeerConnected()
        assertEquals(RemoteRerankCoordinator.LinkDegradeState.HEALTHY, coord.degradeState)
        val g2 = coord.nextGeneration()
        assertTrue(coord.schedule(1uL, g2, "qu li", "", sampleExactWords()))
        scheduler.advanceBy(RemoteRerankCoordinator.DEBOUNCE_MS)
        val g3 = coord.nextGeneration()
        assertTrue(coord.schedule(1uL, g3, "qu li fa", "", sampleExactWords()))
        assertTrue(coord.hasPendingDebounce)

        // Old g2 finishes reporting dead peer (same netGen): must cancel g3's debounce and flip OFFLINE.
        assertTrue(
            hooks.completeNext(
                RemoteRerankCoordinator.RerankResponse(
                    usedRemote = false,
                    lockedFirst = false,
                    candidates = emptyList(),
                    elapsedMs = 3L,
                    timedOut = false,
                    peerConnected = false,
                ),
            ),
        )
        assertEquals(RemoteRerankCoordinator.LinkDegradeState.OFFLINE, coord.degradeState)
        assertFalse(coord.hasPendingDebounce)
        assertEquals(2, hooks.offlineCalls)
    }

    @Test
    fun markPeerOfflineAndReconnectSmoothlyRecoversToHealthyAndPreservesConnectedHysteresis() {
        val scheduler = FakeScheduler()
        val hooks = FakeHooks()
        val coord = RemoteRerankCoordinator(scheduler, { scheduler.nowMs }, hooks)

        // Explicit offline mark (e.g. from next-word remote rerank discovering dead peer).
        hooks.activePeer = false
        coord.markPeerOffline()
        assertEquals(RemoteRerankCoordinator.LinkDegradeState.OFFLINE, coord.degradeState)
        assertEquals(0, coord.consecutiveTimeouts)
        assertEquals(1, hooks.offlineCalls)
        assertFalse(coord.canDispatchRemote())

        // Peer reconnects -> HEALTHY, next successful rerank applies cleanly.
        hooks.activePeer = true
        coord.onPeerConnected()
        assertEquals(RemoteRerankCoordinator.LinkDegradeState.HEALTHY, coord.degradeState)
        assertTrue(coord.canDispatchRemote())

        val g1 = coord.nextGeneration()
        assertTrue(coord.schedule(1uL, g1, "qu li fa", "", sampleExactWords()))
        scheduler.advanceBy(RemoteRerankCoordinator.DEBOUNCE_MS)
        assertTrue(
            hooks.completeNext(
                RemoteRerankCoordinator.RerankResponse(
                    usedRemote = true,
                    lockedFirst = true,
                    candidates = listOf(
                        RemoteRerankCoordinator.RerankCandidateResult("去理发", false),
                        RemoteRerankCoordinator.RerankCandidateResult("区立法", true),
                    ),
                    elapsedMs = 19L,
                    timedOut = false,
                    peerConnected = true,
                ),
            ),
        )
        assertEquals(RemoteRerankCoordinator.LinkDegradeState.HEALTHY, coord.degradeState)
        assertEquals(1, hooks.applied.size)

        // While peerConnected = true, a single transient timeout still preserves hysteresis (no offline/backoff).
        val g2 = coord.nextGeneration()
        assertTrue(coord.schedule(1uL, g2, "qu li fa", "", sampleExactWords()))
        scheduler.advanceBy(RemoteRerankCoordinator.DEBOUNCE_MS)
        assertTrue(
            hooks.completeNext(
                RemoteRerankCoordinator.RerankResponse(
                    usedRemote = false,
                    lockedFirst = false,
                    candidates = emptyList(),
                    elapsedMs = 121L,
                    timedOut = true,
                    peerConnected = true,
                ),
            ),
        )
        assertEquals(RemoteRerankCoordinator.LinkDegradeState.HEALTHY, coord.degradeState)
        assertEquals(1, coord.consecutiveTimeouts)
        assertEquals(1, hooks.offlineCalls)
        assertEquals(0, hooks.backoffCalls)
    }

    @Test
    fun buildPlanCollectsStratifiedFullSpanAndMergePreservesEarlyPrefixesAfterPrune() {
        val stratified = listOf(
            RemoteRerankCoordinator.CandidateInput("示例组合甲", "shi li zu he jia", consumed = 0, baseScore = -6.7f),
            RemoteRerankCoordinator.CandidateInput("示例噪声乙", "shi li zao sheng yi", consumed = 0, baseScore = -6.9f),
            RemoteRerankCoordinator.CandidateInput("示例备选丙", "shi li bei xuan bing", consumed = 0, baseScore = -8.4f),
            // Stratified early prefixes at #4/#5 (`consumed = 4`)
            RemoteRerankCoordinator.CandidateInput("示例", "shi li", consumed = 4, baseScore = 6.5f),
            RemoteRerankCoordinator.CandidateInput("试力", "shi li", consumed = 4, baseScore = 6.1f),
            // Trailing full-span sentences for expanded panel & PC rerank pool
            RemoteRerankCoordinator.CandidateInput("示例目标丁", "shi li mu biao ding", consumed = 0, baseScore = -8.8f),
            RemoteRerankCoordinator.CandidateInput("示例备选戊", "shi li bei xuan wu", consumed = 0, baseScore = -8.9f),
            // Tier-1 tail completion & Tier-2 trailing prefix
            RemoteRerankCoordinator.CandidateInput("示例补全己", "shi li bu quan ji", consumed = 0, isTailCompletion = true, baseScore = -9.1f),
            RemoteRerankCoordinator.CandidateInput("示", "shi", consumed = 2, baseScore = 3.1f),
        )
        val plan = RemoteRerankCoordinator.buildPlan(stratified, "shi li zu he jia")!!
        assertEquals(0, plan.targetConsumed)
        assertEquals(
            listOf("示例组合甲", "示例噪声乙", "示例备选丙", "示例目标丁", "示例备选戊"),
            plan.localCandidates,
        )

        // PC keeps #1 locked, promotes `示例目标丁` to #2, and neural-cliff-prunes `示例噪声乙`.
        val reranked = listOf(
            stratified[0], // 示例组合甲
            stratified[5], // 示例目标丁
            stratified[6], // 示例备选戊
            stratified[2], // 示例备选丙
        )
        val merged = RemoteRerankCoordinator.mergeRerankedIntoStratified(
            currentWords = stratified,
            reranked = reranked,
            isSameSpan = { !it.isTailCompletion && it.consumed == 0 },
        )
        // Early prefixes `示例` & `试力` MUST stay right at #4/#5 (after the 3 leading full sentences),
        // followed by remaining full sentence `示例备选丙`, then tail hint `示例补全己` and prefix `示`.
        assertEquals(
            listOf("示例组合甲", "示例目标丁", "示例备选戊", "示例", "试力", "示例备选丙", "示例补全己", "示"),
            merged.map { it.text },
        )

        // When no early prefixes are interleaved (standard 26-key or <=3-syl T9), order is plain `reranked + remaining`.
        val unstratified = listOf(
            RemoteRerankCoordinator.CandidateInput("新年", "xin nian", consumed = 0),
            RemoteRerankCoordinator.CandidateInput("信念", "xin nian", consumed = 0),
            RemoteRerankCoordinator.CandidateInput("新娘", "xin niang", consumed = 0, isTailCompletion = true),
            RemoteRerankCoordinator.CandidateInput("新", "xin", consumed = 3),
        )
        val mergedPlain = RemoteRerankCoordinator.mergeRerankedIntoStratified(
            currentWords = unstratified,
            reranked = listOf(unstratified[1], unstratified[0]),
            isSameSpan = { !it.isTailCompletion && it.consumed == 0 },
        )
        assertEquals(listOf("信念", "新年", "新娘", "新"), mergedPlain.map { it.text })
    }

    @Test
    fun softFoldPassthroughKeepsTop1LockedAndPlacesEarlyPrefixesBeforeLowConfidenceItems() {
        val scheduler = FakeScheduler()
        val hooks = FakeHooks()
        val coord = RemoteRerankCoordinator(scheduler, { scheduler.nowMs }, hooks)

        val g1 = coord.nextGeneration()
        assertTrue(coord.schedule(1uL, g1, "ji chu ci ju", "", sampleExactWords()))
        scheduler.advanceBy(RemoteRerankCoordinator.DEBOUNCE_MS)
        assertEquals(1, hooks.dispatched.size)
        // Doc-175 anti-misfire invariant: allowTop1Replace is strictly false.
        assertFalse(hooks.dispatched[0].allowTop1Replace)

        assertTrue(
            hooks.completeNext(
                RemoteRerankCoordinator.RerankResponse(
                    usedRemote = true,
                    lockedFirst = true,
                    candidates = listOf(
                        RemoteRerankCoordinator.RerankCandidateResult("去理发", fromRemote = false, isLowConfidence = false),
                        RemoteRerankCoordinator.RerankCandidateResult("区立法", fromRemote = true, isLowConfidence = true),
                    ),
                    elapsedMs = 24L,
                ),
            ),
        )
        assertEquals(1, hooks.applied.size)
        val appliedResp = hooks.applied[0].second
        assertFalse(appliedResp.candidates[0].isLowConfidence)
        assertTrue(appliedResp.candidates[1].isLowConfidence)

        // Stratified merge with soft-folded items: when only 2 high-confidence sentences remain
        // (out of headCount = 3), early prefixes MUST precede the soft-folded items.
        data class Item(val text: String, val consumed: Int, val tail: Boolean = false, val low: Boolean = false)
        val current = listOf(
            Item("基础此举", 0),
            Item("基础比率", 0),
            Item("基础笔录", 0),
            Item("基础", 5),
            Item("几次", 4),
            Item("基础词库", 0),
            Item("基础秘鲁", 0),
            Item("基", 2),
        )
        val reranked = listOf(
            Item("基础此举", 0, low = false),
            Item("基础词库", 0, low = false),
            Item("基础比率", 0, low = true),
            Item("基础笔录", 0, low = true),
            Item("基础秘鲁", 0, low = true),
        )
        val merged = RemoteRerankCoordinator.mergeRerankedIntoStratified(
            currentWords = current,
            reranked = reranked,
            isSameSpan = { !it.tail && it.consumed == 0 },
            isLowConfidence = { it.low },
        )
        assertEquals(
            listOf("基础此举", "基础词库", "基础", "几次", "基础比率", "基础笔录", "基础秘鲁", "基"),
            merged.map { it.text },
        )
    }
}
