package link.socie.ime.p2p

import uniffi.ime_ffi.InputFieldClass

/**
 * Pure-JVM coordinator for Wave 3B `SAFE-001` sensitive-context + screen-off + 1-RTT PQC prewarm
 * lifecycle transitions across both soft keyboard (`onStartInputView`) and external hardware
 * keyboard (`onStartInput` only) paths.
 */
class SensitiveP2pLifecycleCoordinator(
    private val hooks: Hooks,
) {
    interface Hooks {
        fun setRustSensitiveInputContext(isSensitive: Boolean)
        fun cutoffSensitiveP2p()
        fun onScreenOffSuspendP2p()
    }

    @Volatile
    var isScreenOff: Boolean = false
        private set

    @Volatile
    var isSensitiveInput: Boolean = false
        private set

    val effectiveSensitiveContext: Boolean
        get() = isScreenOff || isSensitiveInput

    /**
     * Called from `onStartInput` (fires even for Bluetooth/USB hardware keyboards when
     * `onStartInputView` is never invoked).
     */
    fun onInputContextChanged(sensitive: Boolean, fieldClass: InputFieldClass) {
        val nextSensitive = sensitive || fieldClass == InputFieldClass.PASSWORD
        isSensitiveInput = nextSensitive
        hooks.setRustSensitiveInputContext(effectiveSensitiveContext)
        if (nextSensitive) {
            hooks.cutoffSensitiveP2p()
        }
    }

    /**
     * Called from `onStartInputView`. Returns `true` ONLY when non-sensitive and screen is on,
     * permitting background 1-RTT PQC prewarm (`prewarmP2pForInput`).
     */
    fun onInputViewShown(sensitive: Boolean, fieldClass: InputFieldClass): Boolean {
        val nextSensitive = sensitive || fieldClass == InputFieldClass.PASSWORD
        isSensitiveInput = nextSensitive
        val blocked = effectiveSensitiveContext
        hooks.setRustSensitiveInputContext(blocked)
        if (blocked) {
            if (nextSensitive) {
                hooks.cutoffSensitiveP2p()
            }
            return false
        }
        return true
    }

    /**
     * Synchronizes initial interactive screen state during service boot (e.g. when Android
     * restarts the IME service while the screen is already off and the prior `ACTION_SCREEN_OFF`
     * broadcast was missed).
     */
    fun syncInitialScreenInteractive(isInteractive: Boolean) {
        if (!isInteractive) {
            isScreenOff = true
            hooks.setRustSensitiveInputContext(true)
        } else {
            isScreenOff = false
            hooks.setRustSensitiveInputContext(effectiveSensitiveContext)
        }
    }

    /**
     * Called on `Intent.ACTION_SCREEN_OFF`: immediately bumps Rust `sensitive_epoch` and closes
     * any in-flight/live P2P session with neutral `b"idle"` before notifying host suspend hooks.
     */
    fun onScreenOff() {
        isScreenOff = true
        hooks.setRustSensitiveInputContext(true)
        hooks.onScreenOffSuspendP2p()
    }

    /**
     * Called on `Intent.ACTION_SCREEN_ON`: clears screen-off suspension without dialing. Sticky
     * password/incognito sensitivity remains enforced until an explicit non-sensitive editor binds.
     */
    fun onScreenOn() {
        isScreenOff = false
        hooks.setRustSensitiveInputContext(effectiveSensitiveContext)
    }

    fun shouldAllowPrewarm(fieldClass: InputFieldClass, isLocalOnly: Boolean): Boolean =
        !isScreenOff && !isSensitiveInput && fieldClass != InputFieldClass.PASSWORD && !isLocalOnly

    fun shouldAllowForceReconnect(isLocalOnly: Boolean): Boolean =
        !isScreenOff && !isSensitiveInput && !isLocalOnly
}

/**
 * Pure-JVM crash-safe orchestrator for CRDT v3 causal incremental sync on Android Keystore
 * encrypted snapshot storage (`user-data.enc` + independent `sync-watermarks-v2.json`).
 *
 * Enforces two strict persistence invariants:
 * 1. Pre-sync flush: dirty local mutations are encrypted & fsynced BEFORE exporting CRDT chunks
 *    (so `persisted_mutation_seq` advances and local mutations are included without crash reuse).
 * 2. Post-sync commit: incoming merged mutations are encrypted & fsynced BEFORE `markSaved(seq)`
 *    atomically commits `sync-watermarks-v2.json`.
 */
object CrdtV3SyncCommitHelper {
    const val SYNC_WATERMARKS_V2_FILE = "sync-watermarks-v2.json"

    fun <R> runWithCrashSafePersistence(
        hasDirty: () -> Boolean,
        exportSnapshot: () -> Pair<ULong, ByteArray>,
        saveEncryptedSnapshot: (ByteArray) -> Unit,
        markSaved: (ULong) -> Unit,
        runSync: () -> R,
        didSyncChange: (R) -> Boolean,
    ): R {
        if (hasDirty()) {
            val (preSeq, preBytes) = exportSnapshot()
            saveEncryptedSnapshot(preBytes)
            markSaved(preSeq)
        }
        val result = runSync()
        if (didSyncChange(result) || hasDirty()) {
            val (postSeq, postBytes) = exportSnapshot()
            saveEncryptedSnapshot(postBytes)
            markSaved(postSeq)
        }
        return result
    }
}
