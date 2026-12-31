package link.socie.ime.security

import android.text.InputType
import android.view.inputmethod.EditorInfo
import java.io.IOException
import java.util.concurrent.CountDownLatch
import java.util.concurrent.TimeUnit
import java.util.concurrent.atomic.AtomicInteger
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertTrue
import org.junit.Test
import uniffi.ime_ffi.InputFieldClass

class ClipboardPrivacyGuardTest {

    private fun editor(inputType: Int, imeOptions: Int = 0): EditorInfo = EditorInfo().apply {
        this.inputType = inputType
        this.imeOptions = imeOptions
    }

    @Test
    fun blocksClipboardUntilExplicitNonSensitiveEditorBinds() {
        val guard = InputPrivacyGuard()
        assertFalse(guard.hasConfirmedNonSensitiveInput)
        assertFalse(guard.canObserveClipboard(nowElapsedMs = 1_000L, isClipSensitive = false))

        // Null or TYPE_NULL editors must not enable clipboard observation.
        guard.onInputStarted(null, nowElapsedMs = 2_000L)
        assertFalse(guard.canObserveClipboard(nowElapsedMs = 2_000L, isClipSensitive = false))

        guard.onInputStarted(editor(InputType.TYPE_NULL), nowElapsedMs = 3_000L)
        assertFalse(guard.canObserveClipboard(nowElapsedMs = 3_000L, isClipSensitive = false))

        // Explicit normal text editor enables observation when clip is non-sensitive.
        guard.onInputStarted(editor(InputType.TYPE_CLASS_TEXT), nowElapsedMs = 4_000L)
        assertTrue(guard.hasConfirmedNonSensitiveInput)
        assertTrue(guard.canObserveClipboard(nowElapsedMs = 4_000L, isClipSensitive = false))
        assertFalse(guard.canObserveClipboard(nowElapsedMs = 4_000L, isClipSensitive = true))
    }

    @Test
    fun passwordStatePersistsAcrossFinishInputViewAndNullFocus() {
        val guard = InputPrivacyGuard()
        val passwordEditor = editor(InputType.TYPE_CLASS_TEXT or InputType.TYPE_TEXT_VARIATION_PASSWORD)
        guard.onInputStarted(passwordEditor, nowElapsedMs = 1_000L)

        assertEquals(InputFieldClass.PASSWORD, guard.fieldClass)
        assertTrue(guard.isPassword)
        assertTrue(guard.isSensitiveContext)
        assertFalse(guard.canObserveClipboard(nowElapsedMs = 1_000L, isClipSensitive = false))

        // Hiding the keyboard (onFinishInputView) must NOT clear password sensitivity.
        guard.onFinishInputView(finishingInput = false)
        assertEquals(InputFieldClass.PASSWORD, guard.fieldClass)
        assertTrue(guard.isPassword)
        assertFalse(guard.canObserveClipboard(nowElapsedMs = 10_000L, isClipSensitive = false))

        guard.onFinishInputView(finishingInput = true)
        guard.onFinishInput()
        guard.onInputStarted(editor(InputType.TYPE_NULL), nowElapsedMs = 12_000L)
        assertEquals(InputFieldClass.PASSWORD, guard.fieldClass)
        assertFalse(guard.canObserveClipboard(nowElapsedMs = 30_000L, isClipSensitive = false))
    }

    @Test
    fun incognitoStatePersistsAcrossFinishInputViewAndEnforcesCooldown() {
        val guard = InputPrivacyGuard()
        val incognitoEditor = editor(InputType.TYPE_CLASS_TEXT, EditorInfo.IME_FLAG_NO_PERSONALIZED_LEARNING)
        guard.onInputStarted(incognitoEditor, nowElapsedMs = 1_000L)

        assertEquals(InputFieldClass.NORMAL, guard.fieldClass)
        assertTrue(guard.noPersonalizedLearning)
        assertTrue(guard.isSensitiveContext)
        assertFalse(guard.canObserveClipboard(nowElapsedMs = 1_500L, isClipSensitive = false))

        // Hiding soft keyboard must NOT reset noPersonalizedLearning.
        guard.onFinishInputView(finishingInput = true)
        assertTrue(guard.noPersonalizedLearning)
        assertFalse(guard.canObserveClipboard(nowElapsedMs = 10_000L, isClipSensitive = false))

        // Switching to explicit normal editor starts the 1500ms cooldown window.
        val normalEditor = editor(InputType.TYPE_CLASS_TEXT)
        guard.onInputStarted(normalEditor, nowElapsedMs = 20_000L)
        assertFalse(guard.noPersonalizedLearning)
        assertTrue(guard.hasConfirmedNonSensitiveInput)

        // Repeated onStartInputView for the same normal editor must not defeat the cooldown.
        guard.onInputStarted(normalEditor, nowElapsedMs = 20_050L)

        assertFalse(guard.canObserveClipboard(nowElapsedMs = 20_000L, isClipSensitive = false))
        assertFalse(guard.canObserveClipboard(nowElapsedMs = 21_499L, isClipSensitive = false))
        assertTrue(guard.canObserveClipboard(nowElapsedMs = 21_500L, isClipSensitive = false))
        assertFalse(guard.canObserveClipboard(nowElapsedMs = 21_500L, isClipSensitive = true))
    }

    @Test
    fun leavingNormalEditorViaFinishInputRevokesClipboardObservation() {
        val guard = InputPrivacyGuard()
        guard.onInputStarted(editor(InputType.TYPE_CLASS_TEXT), nowElapsedMs = 1_000L)
        assertTrue(guard.canObserveClipboard(nowElapsedMs = 1_000L, isClipSensitive = false))

        // Collapsing soft keyboard while remaining bound keeps confirmed normal context.
        guard.onFinishInputView(finishingInput = false)
        assertTrue(guard.canObserveClipboard(nowElapsedMs = 1_500L, isClipSensitive = false))

        // Unbinding from editor revokes clipboard observation (e.g., switching to password manager).
        guard.onFinishInputView(finishingInput = true)
        assertFalse(guard.canObserveClipboard(nowElapsedMs = 2_000L, isClipSensitive = false))
    }

    @Test
    fun clipDescriptionRejectsZeroOrNegativeTimestampWithoutPollutingTombstoneRing() {
        val baseUnix = 1_750_000_000_000L
        val guard = InputPrivacyGuard(guardCreatedUnixMs = baseUnix)
        guard.onInputStarted(editor(InputType.TYPE_CLASS_TEXT), nowElapsedMs = 1_000L, nowUnixMs = baseUnix + 1_000L)

        // Record a real sensitive timestamp tombstone first.
        val sensitiveTs = baseUnix + 1_500L
        assertFalse(
            guard.canObserveClipDescription(
                nowElapsedMs = 1_500L,
                nowUnixMs = baseUnix + 1_500L,
                clipTimestampUnixMs = sensitiveTs,
                isClipSensitive = true,
            ),
        )

        // Repeatedly reject 0L / negative timestamps (both sensitive and non-sensitive);
        // they must fail closed AND never evict real tombstones from the 64-slot ring.
        for (i in 0 until InputPrivacyGuard.MAX_BLOCKED_CLIP_TIMESTAMPS + 32) {
            assertFalse(
                guard.canObserveClipDescription(
                    nowElapsedMs = 2_000L + i,
                    nowUnixMs = baseUnix + 2_000L + i,
                    clipTimestampUnixMs = if (i % 2 == 0) 0L else -5L,
                    isClipSensitive = (i % 3 == 0),
                ),
            )
        }

        // The earlier sensitive tombstone is still intact and blocked.
        assertFalse(
            guard.canObserveClipDescription(
                nowElapsedMs = 10_000L,
                nowUnixMs = baseUnix + 10_000L,
                clipTimestampUnixMs = sensitiveTs,
                isClipSensitive = false,
            ),
        )

        // Subsequent valid non-sensitive clip still passes cleanly.
        assertTrue(
            guard.canObserveClipDescription(
                nowElapsedMs = 10_500L,
                nowUnixMs = baseUnix + 10_500L,
                clipTimestampUnixMs = baseUnix + 10_500L,
                isClipSensitive = false,
            ),
        )
    }

    @Test
    fun clipDescriptionRejectsPreGuardClipCreatedBeforeLeadWindow() {
        val createdUnix = 1_750_000_000_000L
        val guard = InputPrivacyGuard(guardCreatedUnixMs = createdUnix)
        guard.onInputStarted(editor(InputType.TYPE_CLASS_TEXT), nowElapsedMs = 1_000L, nowUnixMs = createdUnix + 1_000L)

        // Clip created strictly before guardCreatedUnixMs - 250ms (e.g. before IME process restart) is rejected.
        assertFalse(
            guard.canObserveClipDescription(
                nowElapsedMs = 2_000L,
                nowUnixMs = createdUnix + 2_000L,
                clipTimestampUnixMs = createdUnix - InputPrivacyGuard.SENSITIVE_WINDOW_LEAD_MS - 1L,
                isClipSensitive = false,
            ),
        )

        // Clip at exact lead boundary guardCreatedUnixMs - 250ms is accepted in a confirmed normal editor.
        assertTrue(
            guard.canObserveClipDescription(
                nowElapsedMs = 2_000L,
                nowUnixMs = createdUnix + 2_000L,
                clipTimestampUnixMs = createdUnix - InputPrivacyGuard.SENSITIVE_WINDOW_LEAD_MS,
                isClipSensitive = false,
            ),
        )
    }

    @Test
    fun clipDescriptionBlocksDelayedSensitiveWindowClipArrivingAfterCooldown() {
        val baseUnix = 1_750_000_000_000L
        val guard = InputPrivacyGuard(guardCreatedUnixMs = baseUnix)
        val passwordEditor = editor(InputType.TYPE_CLASS_TEXT or InputType.TYPE_TEXT_VARIATION_PASSWORD)
        val normalEditor = editor(InputType.TYPE_CLASS_TEXT)

        // Enter password box at T+10s, leave to normal editor at T+20s.
        val enterUnix = baseUnix + 10_000L
        val exitUnix = baseUnix + 20_000L
        guard.onInputStarted(passwordEditor, nowElapsedMs = 10_000L, nowUnixMs = enterUnix)
        guard.onInputStarted(normalEditor, nowElapsedMs = 20_000L, nowUnixMs = exitUnix)

        // Delayed callback arrives > 2,000ms after exiting password box (monotonic cooldown elapsed!).
        val lateElapsed = 25_000L
        val lateUnix = baseUnix + 25_000L

        // Clip timestamp inside [enterUnixMs - 250ms, exitUnixMs + 1500ms] MUST be blocked
        // even when EXTRA_IS_SENSITIVE is false and cooldown has long elapsed.
        assertFalse(
            guard.canObserveClipDescription(
                nowElapsedMs = lateElapsed,
                nowUnixMs = lateUnix,
                clipTimestampUnixMs = enterUnix - InputPrivacyGuard.SENSITIVE_WINDOW_LEAD_MS,
                isClipSensitive = false,
            ),
        )
        assertFalse(
            guard.canObserveClipDescription(
                nowElapsedMs = lateElapsed,
                nowUnixMs = lateUnix,
                clipTimestampUnixMs = enterUnix + 4_000L,
                isClipSensitive = false,
            ),
        )
        assertFalse(
            guard.canObserveClipDescription(
                nowElapsedMs = lateElapsed,
                nowUnixMs = lateUnix,
                clipTimestampUnixMs = exitUnix + InputPrivacyGuard.SENSITIVE_EXIT_COOLDOWN_MS,
                isClipSensitive = false,
            ),
        )

        // A normal clip copied strictly AFTER the sensitive window & cooldown passes cleanly.
        assertTrue(
            guard.canObserveClipDescription(
                nowElapsedMs = lateElapsed,
                nowUnixMs = lateUnix,
                clipTimestampUnixMs = exitUnix + InputPrivacyGuard.SENSITIVE_EXIT_COOLDOWN_MS + 1L,
                isClipSensitive = false,
            ),
        )
    }

    @Test
    fun clipDescriptionTombstonesExtraIsSensitiveAndStaysBlockedAfterExit() {
        val baseUnix = 1_750_000_000_000L
        val guard = InputPrivacyGuard(guardCreatedUnixMs = baseUnix)
        val normalEditor = editor(InputType.TYPE_CLASS_TEXT)
        guard.onInputStarted(normalEditor, nowElapsedMs = 1_000L, nowUnixMs = baseUnix + 1_000L)

        // Clip marked EXTRA_IS_SENSITIVE == true (e.g., from a password manager overlay) is rejected and tombstoned.
        val secretClipTs = baseUnix + 3_000L
        assertFalse(
            guard.canObserveClipDescription(
                nowElapsedMs = 3_000L,
                nowUnixMs = baseUnix + 3_000L,
                clipTimestampUnixMs = secretClipTs,
                isClipSensitive = true,
            ),
        )

        // Later re-check (e.g., delayed executor or re-delivered callback without EXTRA_IS_SENSITIVE) stays blocked.
        assertFalse(
            guard.canObserveClipDescription(
                nowElapsedMs = 8_000L,
                nowUnixMs = baseUnix + 8_000L,
                clipTimestampUnixMs = secretClipTs,
                isClipSensitive = false,
            ),
        )

        // A distinct normal clip copied later passes cleanly.
        assertTrue(
            guard.canObserveClipDescription(
                nowElapsedMs = 8_500L,
                nowUnixMs = baseUnix + 8_500L,
                clipTimestampUnixMs = baseUnix + 8_500L,
                isClipSensitive = false,
            ),
        )
    }

    @Test
    fun clipDescriptionEnforcesMonotonicCooldownAgainstWallClockRollback() {
        val baseUnix = 1_750_000_000_000L
        val guard = InputPrivacyGuard(guardCreatedUnixMs = baseUnix)
        val passwordEditor = editor(InputType.TYPE_CLASS_TEXT or InputType.TYPE_TEXT_VARIATION_PASSWORD)
        val normalEditor = editor(InputType.TYPE_CLASS_TEXT)

        guard.onInputStarted(passwordEditor, nowElapsedMs = 10_000L, nowUnixMs = baseUnix + 10_000L)
        guard.onInputStarted(normalEditor, nowElapsedMs = 20_000L, nowUnixMs = baseUnix + 20_000L)

        // Even if system wall clock jumps forward past exitUnix + 1500ms while monotonic elapsed
        // is still inside the 1500ms cooldown, monotonic cooldown MUST reject and tombstone the clip.
        val jumpedClipTs = baseUnix + 30_000L
        assertFalse(
            guard.canObserveClipDescription(
                nowElapsedMs = 21_499L,
                nowUnixMs = jumpedClipTs,
                clipTimestampUnixMs = jumpedClipTs,
                isClipSensitive = false,
            ),
        )

        // Because jumpedClipTs was tombstoned during cooldown, it stays blocked even after cooldown elapses.
        assertFalse(
            guard.canObserveClipDescription(
                nowElapsedMs = 25_000L,
                nowUnixMs = baseUnix + 35_000L,
                clipTimestampUnixMs = jumpedClipTs,
                isClipSensitive = false,
            ),
        )

        // Fresh normal clip after monotonic cooldown elapses passes cleanly.
        assertTrue(
            guard.canObserveClipDescription(
                nowElapsedMs = 25_000L,
                nowUnixMs = baseUnix + 35_000L,
                clipTimestampUnixMs = baseUnix + 35_000L,
                isClipSensitive = false,
            ),
        )
    }

    @Test
    fun clampRemoteTimestampPreventsFutureTtlBypassAndUlongOverflow() {
        val nowMs = 1_750_000_000_000L
        // Past timestamp is preserved so 24h expiry continues to work normally.
        assertEquals(
            nowMs - 60_000L,
            ClipboardSecurityPolicy.clampRemoteTimestampMs((nowMs - 60_000L).toULong(), nowMs),
        )
        // Future timestamp is clamped to local current time.
        assertEquals(
            nowMs,
            ClipboardSecurityPolicy.clampRemoteTimestampMs((nowMs + 86_400_000L * 365L).toULong(), nowMs),
        )
        // ULong.MAX_VALUE must not wrap to a negative Long.
        assertEquals(
            nowMs,
            ClipboardSecurityPolicy.clampRemoteTimestampMs(ULong.MAX_VALUE, nowMs),
        )
        // Zero timestamp clamps to positive floor 1L.
        assertEquals(
            1L,
            ClipboardSecurityPolicy.clampRemoteTimestampMs(0uL, nowMs),
        )
    }

    @Test
    fun mdnsEpochPolicyRejectsStaleCancelledSensitiveAndLocalOnly() {
        assertTrue(
            ClipboardSecurityPolicy.isMdnsEpochAllowed(
                taskEpoch = 5uL,
                currentEpoch = 5uL,
                cancelledEpoch = 4uL,
                isSensitive = false,
                isLocalOnly = false,
            ),
        )
        // Stale epoch after editor switched.
        assertFalse(
            ClipboardSecurityPolicy.isMdnsEpochAllowed(
                taskEpoch = 5uL,
                currentEpoch = 6uL,
                cancelledEpoch = 4uL,
                isSensitive = false,
                isLocalOnly = false,
            ),
        )
        // Cancelled during credentialsStore.load() on the same epoch (e.g., switched to LOCAL_ONLY or sleep).
        assertFalse(
            ClipboardSecurityPolicy.isMdnsEpochAllowed(
                taskEpoch = 5uL,
                currentEpoch = 5uL,
                cancelledEpoch = 5uL,
                isSensitive = false,
                isLocalOnly = false,
            ),
        )
        // Sensitive field or LOCAL_ONLY.
        assertFalse(
            ClipboardSecurityPolicy.isMdnsEpochAllowed(
                taskEpoch = 5uL,
                currentEpoch = 5uL,
                cancelledEpoch = 0uL,
                isSensitive = true,
                isLocalOnly = false,
            ),
        )
        assertFalse(
            ClipboardSecurityPolicy.isMdnsEpochAllowed(
                taskEpoch = 5uL,
                currentEpoch = 5uL,
                cancelledEpoch = 0uL,
                isSensitive = false,
                isLocalOnly = true,
            ),
        )
    }

    @Test
    fun mdnsRecoversAfterSwitchingLocalOnlyBackToCollaborativeInSameEditor() {
        var currentEpoch = 5uL
        var cancelledEpoch = 0uL

        // Active collaborative session on epoch 5.
        assertTrue(
            ClipboardSecurityPolicy.isMdnsEpochAllowed(
                taskEpoch = currentEpoch,
                currentEpoch = currentEpoch,
                cancelledEpoch = cancelledEpoch,
                isSensitive = false,
                isLocalOnly = false,
            ),
        )

        // Switching to LOCAL_ONLY cancels through epoch 5.
        cancelledEpoch = maxOf(cancelledEpoch, currentEpoch)
        assertFalse(
            ClipboardSecurityPolicy.isMdnsEpochAllowed(
                taskEpoch = 5uL,
                currentEpoch = currentEpoch,
                cancelledEpoch = cancelledEpoch,
                isSensitive = false,
                isLocalOnly = true,
            ),
        )

        // Switching back to collaborative mode in the same editor bumps epoch to 6.
        currentEpoch += 1uL
        // Old epoch 5 task remains rejected.
        assertFalse(
            ClipboardSecurityPolicy.isMdnsEpochAllowed(
                taskEpoch = 5uL,
                currentEpoch = currentEpoch,
                cancelledEpoch = cancelledEpoch,
                isSensitive = false,
                isLocalOnly = false,
            ),
        )
        // Fresh epoch 6 task is allowed immediately.
        assertTrue(
            ClipboardSecurityPolicy.isMdnsEpochAllowed(
                taskEpoch = currentEpoch,
                currentEpoch = currentEpoch,
                cancelledEpoch = cancelledEpoch,
                isSensitive = false,
                isLocalOnly = false,
            ),
        )
    }

    @Test
    fun imeWindowSecureFlagRequiredOnPasswordOrClipboardPanel() {
        assertFalse(ClipboardSecurityPolicy.shouldSecureImeWindow(isPassword = false, isClipboardPanelOpen = false))
        assertTrue(ClipboardSecurityPolicy.shouldSecureImeWindow(isPassword = true, isClipboardPanelOpen = false))
        assertTrue(ClipboardSecurityPolicy.shouldSecureImeWindow(isPassword = false, isClipboardPanelOpen = true))
        assertTrue(ClipboardSecurityPolicy.shouldSecureImeWindow(isPassword = true, isClipboardPanelOpen = true))
    }

    @Test
    fun hubRevocationCoordinatorRetainsPendingDigestAcrossTransientIoFailure() {
        val coordinator = HubRevocationRetryCoordinator()
        var sessionSlot: String? = "sha384-revoked-token-1"
        val attempts = AtomicInteger(0)

        // First drain consumes from sessionSlot, hits transient Keystore/fsync IOException.
        val first = coordinator.drainAndPersist(
            takePendingTokenSha384 = { sessionSlot.also { sessionSlot = null } },
            applyAtomicUnlink = { sha ->
                assertEquals("sha384-revoked-token-1", sha)
                if (attempts.incrementAndGet() == 1) {
                    throw IOException("transient fsync failure")
                }
                true
            },
        )
        assertFalse(first)
        assertTrue("Revoked digest must remain queued after transient failure", coordinator.hasPendingRetry())

        // Second drain sees sessionSlot == null, automatically retries retained digest and succeeds.
        val second = coordinator.drainAndPersist(
            takePendingTokenSha384 = { sessionSlot },
            applyAtomicUnlink = { sha ->
                assertEquals("sha384-revoked-token-1", sha)
                attempts.incrementAndGet()
                true
            },
        )
        assertTrue(second)
        assertEquals(2, attempts.get())
        assertFalse(coordinator.hasPendingRetry())
    }

    @Test
    fun hubRevocationCoordinatorClearsStaleDigestWhenTokenWasConcurrentlyRelinked() {
        val coordinator = HubRevocationRetryCoordinator()
        val storeLock = Any()
        var persistedToken = "sha384-old-token"
        var persistedPeerAddr: String? = "192.168.1.50:9443"
        var sessionSlot: String? = "sha384-old-token"

        // First attempt fails transiently while old token is still on disk.
        assertFalse(
            coordinator.drainAndPersist(
                takePendingTokenSha384 = { sessionSlot.also { sessionSlot = null } },
                applyAtomicUnlink = { throw IOException("busy keystore") },
            ),
        )
        assertTrue(coordinator.hasPendingRetry())

        // Concurrently, user links a brand new Hub account + pairs a PC under storeLock.
        synchronized(storeLock) {
            persistedToken = "sha384-brand-new-token"
            persistedPeerAddr = "192.168.1.99:9443"
        }

        // Retry runs atomically under storeLock: sees SHA mismatch, preserves new token & peer addr, clears retry.
        val unlinked = coordinator.drainAndPersist(
            takePendingTokenSha384 = { null },
            applyAtomicUnlink = { revokedSha ->
                synchronized(storeLock) {
                    if (persistedToken != revokedSha) return@synchronized false
                    persistedToken = ""
                    persistedPeerAddr = null
                    true
                }
            },
        )
        assertFalse(unlinked)
        assertFalse(coordinator.hasPendingRetry())
        assertEquals("sha384-brand-new-token", persistedToken)
        assertEquals("192.168.1.99:9443", persistedPeerAddr)
    }

    @Test
    fun hubRevocationCoordinatorSerializesConcurrentCallersWithoutDoubleUnlink() {
        val coordinator = HubRevocationRetryCoordinator()
        val storeLock = Any()
        var persistedToken: String? = "sha384-token-race"
        val unlinkCount = AtomicInteger(0)
        val entered = CountDownLatch(1)
        val release = CountDownLatch(1)
        val finished = CountDownLatch(2)
        val results = BooleanArray(2)

        val t1 = Thread {
            results[0] = coordinator.drainAndPersist(
                takePendingTokenSha384 = { "sha384-token-race" },
                applyAtomicUnlink = { sha ->
                    entered.countDown()
                    release.await(2, TimeUnit.SECONDS)
                    synchronized(storeLock) {
                        if (persistedToken != sha) return@synchronized false
                        persistedToken = null
                        unlinkCount.incrementAndGet()
                        true
                    }
                },
            )
            finished.countDown()
        }
        val t2 = Thread {
            entered.await(2, TimeUnit.SECONDS)
            results[1] = coordinator.drainAndPersist(
                takePendingTokenSha384 = { null },
                applyAtomicUnlink = { sha ->
                    synchronized(storeLock) {
                        if (persistedToken != sha) return@synchronized false
                        persistedToken = null
                        unlinkCount.incrementAndGet()
                        true
                    }
                },
            )
            finished.countDown()
        }

        t1.start()
        t2.start()
        assertTrue(entered.await(2, TimeUnit.SECONDS))
        release.countDown()
        assertTrue(finished.await(5, TimeUnit.SECONDS))
        assertEquals(1, unlinkCount.get())
        assertTrue(results[0])
        assertFalse(results[1])
        assertFalse(coordinator.hasPendingRetry())
    }
}
