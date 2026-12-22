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
 *   password or incognito field.
 */
class InputPrivacyGuard {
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

    val isPassword: Boolean
        get() = fieldClass == InputFieldClass.PASSWORD

    val isSensitiveContext: Boolean
        get() = isPassword || noPersonalizedLearning

    /**
     * Synchronizes input sensitivity from `onStartInput` or `onStartInputView`.
     * Null or `TYPE_NULL` editors clear [hasConfirmedNonSensitiveInput] without downgrading an
     * already-active sensitive state.
     */
    fun onInputStarted(info: EditorInfo?, nowElapsedMs: Long) {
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
                hasConfirmedNonSensitiveInput = false
            } else {
                if (wasSensitive) {
                    lastSensitiveExitElapsedMs = nowElapsedMs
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
        synchronized(lock) {
            if (fieldClass == InputFieldClass.PASSWORD || noPersonalizedLearning) return false
            if (!hasConfirmedNonSensitiveInput) return false
            val exitAt = lastSensitiveExitElapsedMs
            if (exitAt != Long.MIN_VALUE) {
                val elapsed = nowElapsedMs - exitAt
                if (elapsed < cooldownMs) return false
            }
            return true
        }
    }

    companion object {
        const val SENSITIVE_EXIT_COOLDOWN_MS = 1_500L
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

