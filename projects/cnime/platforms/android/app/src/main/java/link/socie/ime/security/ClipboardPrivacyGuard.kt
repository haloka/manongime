package link.socie.ime.security

import android.text.InputType
import android.view.inputmethod.EditorInfo
import uniffi.ime_ffi.InputFieldClass

/**
 * Sticky input-privacy state machine preventing clipboard/P2P leakage across:
 * - hardware-keyboard password/incognito fields where `onStartInputView` never fires;
 * - soft-keyboard dismissal (`onFinishInputView`) where sensitive state must NOT reset early;
 * - unfocused / `TYPE_NULL` transitions (e.g., tapping "Copy" in a password manager);
 * - delayed clipboard callbacks arriving within [SENSITIVE_EXIT_COOLDOWN_MS] after leaving a
 *   password or incognito field;
 * - delayed callbacks arriving > [SENSITIVE_EXIT_COOLDOWN_MS] later whose
 *   `ClipDescription.timestamp` originated during a sensitive wall-clock window
 *   `[enterUnixMs - SENSITIVE_WINDOW_LEAD_MS, exitUnixMs + SENSITIVE_EXIT_COOLDOWN_MS]`,
 *   before guard creation, with unknown `timestamp <= 0L`, or with `EXTRA_IS_SENSITIVE`.
 */
class InputPrivacyGuard(
    private val guardCreatedUnixMs: Long = System.currentTimeMillis(),
) {
    private data class SensitiveWallWindow(
        val enterUnixMs: Long,
        val exitUnixMs: Long,
    )

    private val lock = Any()

    @Volatile
    var fieldClass: InputFieldClass = InputFieldClass.NORMAL
        private set

    @Volatile
    var noPersonalizedLearning: Boolean = false
        private set

    @Volatile
    var hasConfirmedNonSensitiveInput: Boolean = false
        private set

    @Volatile
    private var lastSensitiveExitElapsedMs: Long = Long.MIN_VALUE

    private var activeSensitiveMinUnixMs: Long = Long.MIN_VALUE
    private var activeSensitiveMaxUnixMs: Long = Long.MIN_VALUE
    private val sensitiveWindows = ArrayDeque<SensitiveWallWindow>(MAX_SENSITIVE_WINDOWS)
    private val blockedClipTimestamps = ArrayDeque<Long>(MAX_BLOCKED_CLIP_TIMESTAMPS)

    val isPassword: Boolean
        get() = fieldClass == InputFieldClass.PASSWORD

    val isSensitiveContext: Boolean
        get() = isPassword || noPersonalizedLearning

    /**
     * Synchronizes input sensitivity from `onStartInput` or `onStartInputView`.
     * Null or `TYPE_NULL` editors clear [hasConfirmedNonSensitiveInput] without downgrading an
     * already-active sensitive state.
     */
    fun onInputStarted(
        info: EditorInfo?,
        nowElapsedMs: Long,
        nowUnixMs: Long = System.currentTimeMillis(),
    ) {
        synchronized(lock) {
            if (info == null || info.inputType == InputType.TYPE_NULL) {
                hasConfirmedNonSensitiveInput = false
                return
            }
            val nextClass = InputPrivacyClassifier.classify(info)
            val nextNoPersonalized = (info.imeOptions and EditorInfo.IME_FLAG_NO_PERSONALIZED_LEARNING) != 0
            val wasSensitive = fieldClass == InputFieldClass.PASSWORD || noPersonalizedLearning
            val nextSensitive = nextClass == InputFieldClass.PASSWORD || nextNoPersonalized

            fieldClass = nextClass
            noPersonalizedLearning = nextNoPersonalized
            if (nextSensitive) {
                if (!wasSensitive || activeSensitiveMinUnixMs == Long.MIN_VALUE) {
                    activeSensitiveMinUnixMs = nowUnixMs
                    activeSensitiveMaxUnixMs = nowUnixMs
                } else {
                    activeSensitiveMinUnixMs = minOf(activeSensitiveMinUnixMs, nowUnixMs)
                    activeSensitiveMaxUnixMs = maxOf(activeSensitiveMaxUnixMs, nowUnixMs)
                }
                hasConfirmedNonSensitiveInput = false
            } else {
                if (wasSensitive) {
                    lastSensitiveExitElapsedMs = nowElapsedMs
                    recordSensitiveWindowLocked(
                        enterUnixMs = activeSensitiveMinUnixMs,
                        maxSeenUnixMs = activeSensitiveMaxUnixMs,
                        exitUnixMs = nowUnixMs,
                    )
                    activeSensitiveMinUnixMs = Long.MIN_VALUE
                    activeSensitiveMaxUnixMs = Long.MIN_VALUE
                }
                hasConfirmedNonSensitiveInput = true
            }
        }
    }

    /**
     * Soft keyboard hidden: NEVER resets [fieldClass] or [noPersonalizedLearning].
     * Sensitive state persists until an explicit non-password, non-incognito editor starts.
     */
    fun onFinishInputView(finishingInput: Boolean) {
        synchronized(lock) {
            if (finishingInput) {
                hasConfirmedNonSensitiveInput = false
            }
        }
    }

    /**
     * Unbound from host editor: retains sticky sensitive state and revokes confirmed non-sensitive
     * clipboard observation until a new explicit non-sensitive editor binds.
     */
    fun onFinishInput() {
        synchronized(lock) {
            hasConfirmedNonSensitiveInput = false
        }
    }

    /**
     * Returns true ONLY when the IME is currently bound to a confirmed non-password, non-incognito
     * editor, the clip is not marked sensitive, and the post-sensitive cooldown window has elapsed.
     */
    fun canObserveClipboard(
        nowElapsedMs: Long,
        isClipSensitive: Boolean,
        cooldownMs: Long = SENSITIVE_EXIT_COOLDOWN_MS,
    ): Boolean {
        if (isClipSensitive) return false
        val effectiveCooldownMs = cooldownMs.coerceAtLeast(0L)
        synchronized(lock) {
            return canObserveClipboardLocked(nowElapsedMs, effectiveCooldownMs)
        }
    }

    /**
     * Toast-free gate evaluated purely on `ClipboardManager.primaryClipDescription` metadata
     * before ever touching `primaryClip` (and re-evaluated before background persistence/sync).
     *
     * Rejects fail-closed when:
     * - [isClipSensitive] is true (records [clipTimestampUnixMs] tombstone when `> 0L`);
     * - [clipTimestampUnixMs] `<= 0L` (unknown timestamp; never pollutes [blockedClipTimestamps]);
     * - [clipTimestampUnixMs] `< guardCreatedUnixMs - SENSITIVE_WINDOW_LEAD_MS` (pre-guard clip);
     * - [clipTimestampUnixMs] is already tombstoned in [blockedClipTimestamps];
     * - currently in a sensitive context or [clipTimestampUnixMs] falls inside any recorded
     *   sensitive wall-clock window `[enterUnixMs - 250ms, exitUnixMs + cooldownMs]` (records
     *   tombstone when `> 0L`);
     * - [canObserveClipboard] is false (unconfirmed editor or monotonic post-sensitive cooldown,
     *   recording tombstone when `> 0L`).
     */
    fun canObserveClipDescription(
        nowElapsedMs: Long,
        nowUnixMs: Long,
        clipTimestampUnixMs: Long,
        isClipSensitive: Boolean,
        cooldownMs: Long = SENSITIVE_EXIT_COOLDOWN_MS,
    ): Boolean {
        val effectiveCooldownMs = cooldownMs.coerceAtLeast(0L)
        synchronized(lock) {
            if (isClipSensitive) {
                recordBlockedClipTimestampLocked(clipTimestampUnixMs)
                return false
            }
            if (clipTimestampUnixMs <= 0L) {
                return false
            }
            if (clipTimestampUnixMs < safeSub(guardCreatedUnixMs, SENSITIVE_WINDOW_LEAD_MS)) {
                return false
            }
            val currentlySensitive = fieldClass == InputFieldClass.PASSWORD || noPersonalizedLearning
            if (currentlySensitive) {
                if (nowUnixMs > 0L && activeSensitiveMinUnixMs != Long.MIN_VALUE) {
                    activeSensitiveMinUnixMs = minOf(activeSensitiveMinUnixMs, nowUnixMs)
                    activeSensitiveMaxUnixMs = maxOf(activeSensitiveMaxUnixMs, nowUnixMs)
                }
                recordBlockedClipTimestampLocked(clipTimestampUnixMs)
                return false
            }
            if (blockedClipTimestamps.contains(clipTimestampUnixMs)) {
                return false
            }
            if (isWithinRecordedSensitiveWindowLocked(clipTimestampUnixMs, effectiveCooldownMs)) {
                recordBlockedClipTimestampLocked(clipTimestampUnixMs)
                return false
            }
            if (!canObserveClipboardLocked(nowElapsedMs, effectiveCooldownMs)) {
                recordBlockedClipTimestampLocked(clipTimestampUnixMs)
                return false
            }
            return true
        }
    }

    private fun canObserveClipboardLocked(nowElapsedMs: Long, cooldownMs: Long): Boolean {
        if (fieldClass == InputFieldClass.PASSWORD || noPersonalizedLearning) return false
        if (!hasConfirmedNonSensitiveInput) return false
        val exitAt = lastSensitiveExitElapsedMs
        if (exitAt != Long.MIN_VALUE) {
            val elapsed = nowElapsedMs - exitAt
            if (elapsed < cooldownMs) return false
        }
        return true
    }

    private fun recordSensitiveWindowLocked(
        enterUnixMs: Long,
        maxSeenUnixMs: Long,
        exitUnixMs: Long,
    ) {
        val windowEnter = if (enterUnixMs != Long.MIN_VALUE) {
            minOf(enterUnixMs, exitUnixMs)
        } else {
            exitUnixMs
        }
        val windowExit = if (maxSeenUnixMs != Long.MIN_VALUE) {
            maxOf(maxSeenUnixMs, exitUnixMs)
        } else {
            exitUnixMs
        }
        if (sensitiveWindows.size >= MAX_SENSITIVE_WINDOWS) {
            sensitiveWindows.removeFirst()
        }
        sensitiveWindows.addLast(SensitiveWallWindow(windowEnter, windowExit))
    }

    private fun isWithinRecordedSensitiveWindowLocked(
        clipTimestampUnixMs: Long,
        cooldownMs: Long,
    ): Boolean {
        for (window in sensitiveWindows) {
            val start = safeSub(window.enterUnixMs, SENSITIVE_WINDOW_LEAD_MS)
            val end = safeAdd(window.exitUnixMs, cooldownMs)
            if (clipTimestampUnixMs in start..end) {
                return true
            }
        }
        return false
    }

    private fun recordBlockedClipTimestampLocked(clipTimestampUnixMs: Long) {
        if (clipTimestampUnixMs <= 0L) return
        if (blockedClipTimestamps.contains(clipTimestampUnixMs)) return
        if (blockedClipTimestamps.size >= MAX_BLOCKED_CLIP_TIMESTAMPS) {
            blockedClipTimestamps.removeFirst()
        }
        blockedClipTimestamps.addLast(clipTimestampUnixMs)
    }

    private fun safeSub(value: Long, delta: Long): Long =
        if (value > Long.MIN_VALUE + delta) value - delta else Long.MIN_VALUE

    private fun safeAdd(value: Long, delta: Long): Long =
        if (value < Long.MAX_VALUE - delta) value + delta else Long.MAX_VALUE

    companion object {
        const val SENSITIVE_EXIT_COOLDOWN_MS = 1_500L
        const val SENSITIVE_WINDOW_LEAD_MS = 250L
        const val MAX_SENSITIVE_WINDOWS = 64
        const val MAX_BLOCKED_CLIP_TIMESTAMPS = 64
    }
}

/** Pure-Kotlin security helpers shared by IME & Settings and verified via fast JVM unit tests. */
object ClipboardSecurityPolicy {
    /**
     * Clamps remote peer timestamps to `min(remoteUnixMs, nowMs)` (and at least `1L`) so a
     * clock-skewed or hostile peer cannot bypass the 24-hour clipboard TTL or overflow `Long`.
     */
    fun clampRemoteTimestampMs(remoteUnixMs: ULong, nowMs: Long): Long {
        val safeNow = nowMs.coerceAtLeast(1L)
        val asLong = if (remoteUnixMs > Long.MAX_VALUE.toULong()) Long.MAX_VALUE else remoteUnixMs.toLong()
        return minOf(asLong, safeNow).coerceAtLeast(1L)
    }

    /**
     * Authorizes starting or accepting an mDNS discovery attempt bound to [taskEpoch].
     * Rejects stale epochs, cancelled epochs, sensitive fields, and local-only mode.
     */
    fun isMdnsEpochAllowed(
        taskEpoch: ULong,
        currentEpoch: ULong,
        cancelledEpoch: ULong,
        isSensitive: Boolean,
        isLocalOnly: Boolean,
    ): Boolean =
        taskEpoch == currentEpoch &&
            taskEpoch > cancelledEpoch &&
            !isSensitive &&
            !isLocalOnly

    /** Determines whether the IME window must hold `WindowManager.LayoutParams.FLAG_SECURE`. */
    fun shouldSecureImeWindow(isPassword: Boolean, isClipboardPanelOpen: Boolean): Boolean =
        isPassword || isClipboardPanelOpen
}

/**
 * Serializes draining Hub HTTP 401 token-revocation signals and guarantees transient disk/Keystore
 * write failures never lose the pending revocation digest.
 *
 * Lock ordering invariant: `coordinatorLock` -> `KeystoreCredentialsStore.storeLock` (never reversed).
 */
class HubRevocationRetryCoordinator {
    private val lock = Any()
    private var pendingTokenSha384: String? = null

    fun hasPendingRetry(): Boolean = synchronized(lock) { pendingTokenSha384 != null }

    /**
     * Pulls any fresh revoked token SHA-384 via [takePendingTokenSha384] (merging with any
     * previously failed retry digest), then executes [applyAtomicUnlink] inside the caller's
     * atomic credentials store lock.
     *
     * - If [applyAtomicUnlink] succeeds (`true` = unlinked & persisted; `false` = already unlinked
     *   or token replaced by a newer Hub link), the pending retry slot is cleared.
     * - If [applyAtomicUnlink] throws (e.g., transient Keystore/fsync I/O failure), the digest is
     *   retained for automatic retry on the next invocation and `false` is returned.
     */
    fun drainAndPersist(
        takePendingTokenSha384: () -> String?,
        applyAtomicUnlink: (revokedTokenSha384: String) -> Boolean,
        onFailure: (Throwable) -> Unit = {},
    ): Boolean = synchronized(lock) {
        val fresh = takePendingTokenSha384()?.trim()?.takeIf { it.isNotEmpty() }
        if (fresh != null) {
            pendingTokenSha384 = fresh
        }
        val targetSha = pendingTokenSha384 ?: return@synchronized false
        try {
            val unlinked = applyAtomicUnlink(targetSha)
            pendingTokenSha384 = null
            unlinked
        } catch (t: Throwable) {
            onFailure(t)
            false
        }
    }
}

