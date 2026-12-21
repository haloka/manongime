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
 * Snapshot of a just-committed text operation that can be atomically reversed by a single
 * Backspace tap (Project Iron Rule #6: interaction controllability & reversibility).
 */
data class UndoCommitSnapshot(
    val committedText: String,
    val restoreComposing26: String = "",
    val restoreT9LockedSyllables: List<String> = emptyList(),
    val restoreT9LockedDigits: List<String> = emptyList(),
    val restoreT9Digits: String = "",
    /** Optional literal text written back after deleting [committedText] (e.g. ". " -> " "). */
    val restoreLiteralText: String = "",
) {
    val restoresComposition: Boolean
        get() = restoreComposing26.isNotEmpty() || restoreT9LockedSyllables.isNotEmpty() || restoreT9Digits.isNotEmpty()
}

/**
 * Holds at most one pending reversible commit. Automatically refuses to fire unless the text
 * immediately before the cursor still matches [UndoCommitSnapshot.committedText], preventing
 * accidental deletion if the host app moved the cursor or mutated the text asynchronously.
 */
class UndoCommitBuffer {
    private var pending: UndoCommitSnapshot? = null

    val hasPending: Boolean
        get() = pending != null

    fun record(snapshot: UndoCommitSnapshot) {
        if (snapshot.committedText.isEmpty()) {
            pending = null
            return
        }
        pending = snapshot
    }

    fun clear() {
        pending = null
    }

    /**
     * Consumes and returns the pending snapshot iff [textBeforeCursor] still ends with its
     * [UndoCommitSnapshot.committedText]; otherwise clears the stale snapshot and returns null.
     */
    fun consumeIfMatching(textBeforeCursor: String): UndoCommitSnapshot? {
        val snap = pending ?: return null
        pending = null
        return if (textBeforeCursor.endsWith(snap.committedText)) snap else null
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
