package link.socie.ime

/**
 * Pure-Kotlin editing state helpers extracted from [CnimeInputMethodService] so core IME
 * ergonomics (atomic single-backspace undo commit, English double-space period, keyboard height
 * presets) can be exhaustively verified with fast JVM unit tests.
 */
object KeyHeightPreset {
    const val COMPACT = 0
    const val NORMAL = 1
    const val COMFORTABLE = 2

    val NAMES = listOf("紧凑", "标准", "舒适")

    fun factorFor(preset: Int): Float = when (preset) {
        COMPACT -> 0.88f
        COMFORTABLE -> 1.12f
        else -> 1.0f
    }
}

/**
 * Pure-Kotlin optimistic display tracker for Chinese 9-key (T9) composition.
 *
 * Prevents per-keystroke flicker back to raw digits while asynchronous Rust decoding is in flight,
 * while guaranteeing that Backspace immediately reflects the deleted character (never leaving
 * stale deleted characters on screen) and syllable locking stitches cleanly without flashing blank.
 */
class T9DisplayState {
    private var lastLockedSyllables: List<String> = emptyList()
    private var lastDecodedDigits: String = ""
    private var lastDecodedDisplay: String = ""

    fun clear() {
        lastLockedSyllables = emptyList()
        lastDecodedDigits = ""
        lastDecodedDisplay = ""
    }

    /** Records an authoritative decoded display string returned by `decodeT9`. */
    fun onDecodeResult(lockedSyllables: List<String>, digits: String, decodedDisplay: String) {
        lastLockedSyllables = lockedSyllables.toList()
        lastDecodedDigits = digits
        lastDecodedDisplay = decodedDisplay
    }

    /**
     * Updates optimistic display immediately when the user locks or unlocks a T9 syllable so the
     * top bar and inline composing text never flash blank or fall back to raw locked digits.
     */
    fun onSyllableLocked(lockedSyllables: List<String>, remainingDigits: String) {
        val snapshot = lockedSyllables.toList()
        lastLockedSyllables = snapshot
        lastDecodedDigits = remainingDigits
        lastDecodedDisplay = formatRaw(snapshot, remainingDigits)
    }

    /**
     * Computes the immediate display string for `(lockedSyllables, curDigits)`:
     * - Exact match with last decode -> returns `lastDecodedDisplay`.
     * - Append digits -> optimistically appends only the new suffix onto `lastDecodedDisplay`.
     * - Backspace digits/separator -> immediately trims the exact deleted tail when the decoded
     *   tail has a 1:1 non-separator correspondence with `lastDecodedDigits`, otherwise falls back
     *   to `formatRaw(lockedSyllables, curDigits)` so deleted characters never linger.
     */
    fun displayFor(lockedSyllables: List<String>, curDigits: String): String {
        if (lockedSyllables.isEmpty() && curDigits.isEmpty()) return ""
        val fallback = formatRaw(lockedSyllables, curDigits)
        if (lastDecodedDisplay.isEmpty() || lockedSyllables != lastLockedSyllables) {
            return fallback
        }
        if (curDigits == lastDecodedDigits) {
            return lastDecodedDisplay
        }
        // Append branch: keep previously decoded pinyin prefix and append newly typed digits/separator.
        if (curDigits.startsWith(lastDecodedDigits)) {
            val suffix = curDigits.substring(lastDecodedDigits.length)
            if (suffix.isEmpty()) return lastDecodedDisplay
            if (suffix == "'" && lastDecodedDisplay.endsWith('\'')) return lastDecodedDisplay
            if (lastDecodedDigits.isEmpty() && lockedSyllables.isNotEmpty()) {
                val cleanSuffix = suffix.trimStart('\'')
                if (cleanSuffix.isEmpty()) return lastDecodedDisplay
                return if (lastDecodedDisplay.endsWith('\'')) {
                    lastDecodedDisplay + cleanSuffix
                } else {
                    "$lastDecodedDisplay'$cleanSuffix"
                }
            }
            return lastDecodedDisplay + suffix
        }
        // Backspace branch: immediately remove deleted tail without leaving stale characters.
        if (lastDecodedDigits.startsWith(curDigits) && curDigits.length < lastDecodedDigits.length) {
            if (curDigits.isEmpty()) {
                return formatRaw(lockedSyllables, "")
            }
            val lockedPrefix = if (lockedSyllables.isEmpty()) "" else lockedSyllables.joinToString("'") + "'"
            if (lockedPrefix.isNotEmpty() && !lastDecodedDisplay.startsWith(lockedPrefix)) {
                return fallback
            }
            val tail = lastDecodedDisplay.substring(lockedPrefix.length)
            val prevNonSep = lastDecodedDigits.count { it != '\'' }
            val tailNonSep = tail.count { it != '\'' }
            if (tailNonSep != prevNonSep) {
                return fallback
            }
            val curNonSep = curDigits.count { it != '\'' }
            val toDrop = prevNonSep - curNonSep
            if (toDrop < 0) return fallback
            var end = tail.length
            var dropped = 0
            while (end > 0 && dropped < toDrop) {
                end--
                if (tail[end] != '\'') {
                    dropped++
                }
            }
            if (dropped < toDrop) return fallback
            var trimmed = tail.substring(0, end)
            if (curDigits.endsWith('\'')) {
                if (!trimmed.endsWith('\'')) trimmed += "'"
            } else {
                trimmed = trimmed.trimEnd('\'')
            }
            return lockedPrefix + trimmed
        }
        return fallback
    }

    companion object {
        fun formatRaw(lockedSyllables: List<String>, digits: String): String {
            if (lockedSyllables.isEmpty()) return digits
            val head = lockedSyllables.joinToString("'")
            return if (digits.isEmpty()) head else "$head'$digits"
        }
    }
}

/**
 * Snapshot of an automatic text replacement (such as English double-space `". "` -> `" "`) that
 * must remain atomically reversible by a single Backspace tap (Project Iron Rule #6), independent
 * of the optional composed-pinyin restore switch.
 */
data class AutoReplaceSnapshot(
    val committedText: String,
    val restoreLiteralText: String,
    val recordedAtMs: Long,
)

/**
 * Always-enabled single-step undo buffer strictly for automatic replacements (e.g. double-space
 * period). Enforces a 2-second TTL, ignores long-press key repeat, and validates text before cursor.
 */
class AutoReplaceUndoBuffer(
    private val maxWindowMs: Long = MAX_WINDOW_MS,
) {
    private var pending: AutoReplaceSnapshot? = null

    val hasPending: Boolean
        get() = pending != null

    fun record(committedText: String, restoreLiteralText: String, nowMs: Long) {
        if (committedText.isEmpty()) {
            pending = null
            return
        }
        pending = AutoReplaceSnapshot(committedText, restoreLiteralText, nowMs)
    }

    fun clear() {
        pending = null
    }

    fun consumeIfMatching(
        textBeforeCursor: String,
        nowMs: Long,
        isRepeat: Boolean = false,
    ): AutoReplaceSnapshot? {
        val snap = pending ?: return null
        pending = null
        if (isRepeat) return null
        val elapsed = nowMs - snap.recordedAtMs
        if (elapsed !in 0L..maxWindowMs) return null
        return if (textBeforeCursor.endsWith(snap.committedText)) snap else null
    }

    companion object {
        const val MAX_WINDOW_MS = 2_000L
    }
}

/**
 * Snapshot of an explicitly committed Chinese candidate when the optional short-window
 * "Backspace restores pinyin" preference is enabled.
 */
data class ComposedUndoSnapshot(
    val committedText: String,
    val restoreComposing26: String = "",
    val restoreT9LockedSyllables: List<String> = emptyList(),
    val restoreT9LockedDigits: List<String> = emptyList(),
    val restoreT9Digits: String = "",
    val restoreT9PinyinDisplay: String = "",
    val recordedAtMs: Long = 0L,
) {
    val restoresComposition: Boolean
        get() = restoreComposing26.isNotEmpty() ||
            restoreT9LockedSyllables.isNotEmpty() ||
            restoreT9Digits.isNotEmpty()
}

/**
 * Opt-in (default OFF) single-tap undo buffer for explicitly committed Chinese candidates.
 * Even when enabled, enforces `!isSensitiveInput` (`SAFE-001`, covering both password and
 * incognito fields), a strict 2-second TTL, `!isRepeat` (long-press delete never explodes into
 * pinyin), and suffix verification against text before cursor.
 */
class ComposedUndoBuffer(
    private val maxWindowMs: Long = MAX_WINDOW_MS,
) {
    private var pending: ComposedUndoSnapshot? = null

    val hasPending: Boolean
        get() = pending != null

    fun record(
        snapshot: ComposedUndoSnapshot,
        enabled: Boolean,
        isSensitiveInput: Boolean,
    ) {
        if (!enabled || isSensitiveInput || snapshot.committedText.isEmpty() || !snapshot.restoresComposition) {
            pending = null
            return
        }
        pending = snapshot
    }

    fun clear() {
        pending = null
    }

    fun consumeIfMatching(
        textBeforeCursor: String,
        nowMs: Long,
        enabled: Boolean,
        isSensitiveInput: Boolean,
        isRepeat: Boolean = false,
    ): ComposedUndoSnapshot? {
        val snap = pending ?: return null
        pending = null
        if (!enabled || isSensitiveInput || isRepeat) return null
        val elapsed = nowMs - snap.recordedAtMs
        if (elapsed !in 0L..maxWindowMs) return null
        return if (textBeforeCursor.endsWith(snap.committedText)) snap else null
    }

    companion object {
        const val MAX_WINDOW_MS = 2_000L
    }
}

/**
 * Pure helper deciding when a quick second Space in English mode should convert the trailing
 * single space into `". "`.
 */
object DoubleSpacePeriodHelper {
    const val DEFAULT_WINDOW_MS = 450L

    fun shouldTrigger(
        nowMs: Long,
        lastSpaceMs: Long,
        textBeforeCursor: String,
        windowMs: Long = DEFAULT_WINDOW_MS,
    ): Boolean {
        if (lastSpaceMs <= 0L) return false
        val elapsed = nowMs - lastSpaceMs
        if (elapsed !in 1L..windowMs) return false
        if (textBeforeCursor.length < 2 || !textBeforeCursor.endsWith(' ')) return false
        val prev = textBeforeCursor[textBeforeCursor.length - 2]
        return (prev.code in 0x30..0x39) ||
            (prev.code in 0x41..0x5A) ||
            (prev.code in 0x61..0x7A) ||
            prev == ')' || prev == ']' || prev == '"' || prev == '\''
    }
}

/**
 * Pure-Kotlin state machine governing Android `InputConnection.setComposingText` inline pinyin
 * preview. Tracks the active inline span, strips it from `getTextBeforeCursor` so LM left-context
 * stays pure committed text, and detects external cursor taps to cleanly abort composition.
 */
class InlineComposingTracker {
    sealed class SyncAction {
        data object None : SyncAction()
        data class Set(val text: String) : SyncAction()
        data object Clear : SyncAction()
    }

    var active: Boolean = false
        private set

    var text: String = ""
        private set

    private var lastMutatedAtMs: Long = 0L

    /** Computes the minimal `InputConnection` mutation required to match [displayText]. */
    fun sync(displayText: String, allowed: Boolean, nowMs: Long): SyncAction {
        if (!allowed || displayText.isEmpty()) {
            if (!active) return SyncAction.None
            active = false
            text = ""
            lastMutatedAtMs = nowMs
            return SyncAction.Clear
        }
        if (active && text == displayText) {
            return SyncAction.None
        }
        active = true
        text = displayText
        lastMutatedAtMs = nowMs
        return SyncAction.Set(displayText)
    }

    /**
     * Marks the active composing span as atomically replaced by an `InputConnection.commitText`
     * call (Android replaces and finishes any composing region inside `commitText`).
     */
    fun onCommitText(nowMs: Long) {
        active = false
        text = ""
        lastMutatedAtMs = nowMs
    }

    /** Resets local tracker state after an explicit `finishComposingText()` or view teardown. */
    fun reset() {
        active = false
        text = ""
        lastMutatedAtMs = 0L
    }

    /**
     * Removes our active inline composing preview from the tail of `getTextBeforeCursor` so
     * decoding, personalization, and next-word context only see committed document text.
     */
    fun stripFromLeftContext(rawTextBeforeCursor: String): String {
        if (!active || text.isEmpty()) return rawTextBeforeCursor
        return if (rawTextBeforeCursor.endsWith(text)) {
            rawTextBeforeCursor.substring(0, rawTextBeforeCursor.length - text.length)
        } else {
            rawTextBeforeCursor
        }
    }

    /**
     * Returns true when an `onUpdateSelection` event indicates the user moved the cursor or
     * selected text outside our active inline composing span and composition should be aborted.
     */
    fun shouldAbortOnSelectionUpdate(
        oldSelStart: Int,
        oldSelEnd: Int,
        newSelStart: Int,
        newSelEnd: Int,
        candidatesStart: Int,
        candidatesEnd: Int,
        nowMs: Long,
    ): Boolean {
        if (!active) return false
        // User dragged a non-empty text selection while composing: always abort cleanly.
        if (newSelStart != newSelEnd) return true
        // Standard host callback matching our composing span with cursor at its end.
        if (candidatesStart >= 0 && candidatesEnd >= candidatesStart &&
            newSelStart == candidatesEnd && newSelEnd == candidatesEnd
        ) {
            return false
        }
        // Grace window for asynchronous coalesced/stale callbacks right after our own setComposingText
        // or atomic undo-commit (deleteSurroundingText + setComposingText).
        val elapsed = nowMs - lastMutatedAtMs
        if (elapsed in 0L until SELF_MUTATION_GRACE_MS &&
            (candidatesStart >= 0 || (candidatesStart == -1 && candidatesEnd == -1))
        ) {
            return false
        }
        return true
    }

    companion object {
        const val SELF_MUTATION_GRACE_MS = 150L
    }
}

/**
 * Pure-Kotlin transaction coordinator for committing a direct symbol/digit (including T9 flick-up
 * digits and Space long-press `"0"`):
 * - When composition is active, wraps `commitComposition` + `commitSymbolText` inside a single
 *   `beginBatchEdit` / `endBatchEdit` (always balanced via `try/finally`) so host editors receive
 *   `"第1"` atomically.
 * - Immediately clears all undo buffers and the next-word prediction chain before committing the
 *   trailing symbol so a subsequent single Backspace deletes only the symbol (never exploding the
 *   prior committed Chinese word back into raw pinyin).
 */
internal object CommitSymbolTransaction {
    inline fun execute(
        text: String,
        hasComposition: Boolean,
        beginBatchEdit: () -> Unit,
        endBatchEdit: () -> Unit,
        commitComposition: () -> Unit,
        clearAllUndoBuffers: () -> Unit,
        resetEnglishSpace: () -> Unit,
        clearPredictionChain: () -> Unit,
        commitSymbolText: (String) -> Unit,
    ): Boolean {
        if (text.isEmpty()) return false
        if (hasComposition) beginBatchEdit()
        try {
            if (hasComposition) commitComposition()
            clearAllUndoBuffers()
            resetEnglishSpace()
            clearPredictionChain()
            commitSymbolText(text)
        } finally {
            if (hasComposition) endBatchEdit()
        }
        return true
    }
}
