package link.socie.ime

import kotlin.math.ln

/**
 * Pure-Kotlin editing state helpers extracted from [CnimeInputMethodService] so core IME
 * ergonomics (atomic single-backspace undo commit, English double-space period, keyboard height
 * presets, and T9 arbitrary-slot disambiguation constraints) can be exhaustively verified with
 * fast JVM unit tests.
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
 * Pure `'2'..'9'` half-open digit interval `[startDigit, endDigit)` of one unlocked T9 syllable.
 * Leading locked prefix syllables carry `startDigit == 0 && endDigit == 0`.
 */
data class T9Span(
    val startDigit: Int,
    val endDigit: Int,
    val syllable: String,
) {
    val isUnlockedSpan: Boolean get() = endDigit > startDigit
}

/**
 * Pure `'2'..'9'` half-open digit interval constraint orthogonal to `t9LockedSyllables`.
 */
data class T9Constraint(
    val startDigit: Int,
    val endDigit: Int,
    val syllable: String,
)

/**
 * Computed top-bar T9 syllable pill metadata for one unlocked syllable slot.
 */
data class T9PillSlot(
    val startDigit: Int,
    val endDigit: Int,
    val syllable: String,
    val slotOrdinal: Int,
    val isLocked: Boolean,
    val isAmbiguous: Boolean,
    val entropyBits: Double,
)

/**
 * Target of the collapsed T9 left rail: default `slot 0` prefix locking, or a temporary
 * arbitrary-interval disambiguation view opened by tapping a top-bar syllable pill.
 */
sealed class CollapsedRailTarget {
    data object Slot0Prefix : CollapsedRailTarget()
    data class SlotInterval(
        val startDigit: Int,
        val endDigit: Int,
        val slotOrdinal: Int,
    ) : CollapsedRailTarget()
}

/**
 * Pure-Kotlin controller managing arbitrary-interval T9 syllable constraints (`activeConstraints`)
 * orthogonally to `t9LockedSyllables`, including:
 * - non-overlapping interval merging and removal,
 * - single-tap Backspace atomic constraint undo (`justConstrained`, disabled on key repeat),
 * - exact pure-digit coordinate shifts on prefix lock (`-d_drop`), prefix unlock (`+d_add`),
 *   partial prefix commit (`-d_drop`), and trailing backspace trimming,
 * - 0ms optimistic full-pool filtering and oracle-free max Shannon entropy slot selection.
 */
class T9ConstraintController {
    private var constraints: List<T9Constraint> = emptyList()
    private val undoStack = ArrayDeque<List<T9Constraint>>()

    /** True immediately after applying a constraint; cleared on any other mutation or key repeat. */
    var justConstrained: Boolean = false
        private set

    val activeConstraints: List<T9Constraint>
        get() = constraints

    val isEmpty: Boolean
        get() = constraints.isEmpty()

    fun clear() {
        constraints = emptyList()
        undoStack.clear()
        justConstrained = false
    }

    fun clearJustConstrained() {
        justConstrained = false
    }

    /**
     * Applies `[startDigit, endDigit) = syllable`, replacing any overlapping constraint.
     * Pushes the previous state onto the single-step Backspace undo stack and sets [justConstrained].
     * Returns `true` if the constraint set changed.
     */
    fun applyConstraint(startDigit: Int, endDigit: Int, syllable: String): Boolean {
        val cleanSyl = syllable.trim().lowercase()
        if (startDigit < 0 || endDigit <= startDigit || cleanSyl.isEmpty()) return false
        if (constraints.any { it.startDigit == startDigit && it.endDigit == endDigit && it.syllable == cleanSyl }) {
            return false
        }
        if (undoStack.size >= MAX_UNDO_DEPTH) {
            undoStack.removeFirst()
        }
        undoStack.addLast(constraints)
        val filtered = constraints.filterNot { overlaps(it.startDigit, it.endDigit, startDigit, endDigit) }
        constraints = (filtered + T9Constraint(startDigit, endDigit, cleanSyl)).sortedBy { it.startDigit }
        justConstrained = true
        return true
    }

    /**
     * Removes any active constraint overlapping `[startDigit, endDigit)` and clears single-step
     * Backspace undo history. Returns `true` if at least one constraint was removed.
     */
    fun removeConstraintOverlapping(startDigit: Int, endDigit: Int): Boolean {
        val next = constraints.filterNot { overlaps(it.startDigit, it.endDigit, startDigit, endDigit) }
        if (next.size == constraints.size) {
            justConstrained = false
            return false
        }
        constraints = next
        undoStack.clear()
        justConstrained = false
        return true
    }

    /**
     * Atomically undoes the most recently applied constraint on a single Backspace tap
     * (`!isRepeat && justConstrained`). Key repeats clear the undo guard and return `false`.
     */
    fun undoLastConstraintIfJustConstrained(isRepeat: Boolean): Boolean {
        if (isRepeat || !justConstrained) {
            justConstrained = false
            if (isRepeat) undoStack.clear()
            return false
        }
        justConstrained = false
        val previous = undoStack.removeLastOrNull() ?: return false
        constraints = previous
        return true
    }

    /** Drops any constraint whose `endDigit` exceeds [remainingPureDigitCount] after Backspace. */
    fun onDigitsTrimmedTo(remainingPureDigitCount: Int) {
        val cap = remainingPureDigitCount.coerceAtLeast(0)
        constraints = constraints.filter { it.startDigit >= 0 && it.endDigit > it.startDigit && it.endDigit <= cap }
        undoStack.clear()
        justConstrained = false
    }

    /**
     * Shifts surviving constraints left by `-consumedPureDigits` after locking a leading prefix
     * syllable or committing a partial prefix candidate, dropping any constraint intersecting
     * `[0, consumedPureDigits)`.
     */
    fun onLeadingDigitsConsumed(consumedPureDigits: Int) {
        undoStack.clear()
        justConstrained = false
        if (consumedPureDigits <= 0) return
        constraints = constraints
            .asSequence()
            .filter { it.startDigit >= consumedPureDigits }
            .map {
                T9Constraint(
                    startDigit = it.startDigit - consumedPureDigits,
                    endDigit = it.endDigit - consumedPureDigits,
                    syllable = it.syllable,
                )
            }
            .toList()
    }

    /**
     * Shifts all constraints right by `+prependedPureDigits` after unlocking a leading prefix
     * syllable back into `t9Digits`.
     */
    fun onLeadingDigitsPrepended(prependedPureDigits: Int) {
        undoStack.clear()
        justConstrained = false
        if (prependedPureDigits <= 0) return
        constraints = constraints.map {
            T9Constraint(
                startDigit = it.startDigit + prependedPureDigits,
                endDigit = it.endDigit + prependedPureDigits,
                syllable = it.syllable,
            )
        }
    }

    /** Restores a previously snapshotted constraint set (e.g. opt-in Backspace restore). */
    fun restore(snapshot: List<T9Constraint>) {
        constraints = snapshot
            .filter { it.startDigit >= 0 && it.endDigit > it.startDigit && it.syllable.isNotBlank() }
            .map { it.copy(syllable = it.syllable.trim().lowercase()) }
            .sortedBy { it.startDigit }
        undoStack.clear()
        justConstrained = false
    }

    /** Returns the active constraint overlapping `[startDigit, endDigit)`, or `null` if none. */
    fun constraintForInterval(startDigit: Int, endDigit: Int): T9Constraint? =
        constraints.firstOrNull { overlaps(it.startDigit, it.endDigit, startDigit, endDigit) }

    companion object {
        private const val MAX_UNDO_DEPTH = 16
        private val LN2 = ln(2.0)

        fun countPureT9Digits(raw: CharSequence): Int {
            var count = 0
            for (i in 0 until raw.length) {
                if (raw[i] in '2'..'9') count++
            }
            return count
        }

        fun overlaps(aStart: Int, aEnd: Int, bStart: Int, bEnd: Int): Boolean =
            aEnd > bStart && aStart < bEnd

        /**
         * Checks whether a candidate's unlocked [spans] are compatible with [constraints]:
         * - Every unlocked span overlapping any constraint must match that constraint's exact
         *   interval `[startDigit, endDigit)` and lowercase syllable.
         * - When [requireCoverAll] is `true` (full-sentence candidates), every constraint must be
         *   explicitly realized by a matching unlocked span.
         * - When [requireCoverAll] is `false` (partial prefix candidates), constraints lying
         *   strictly past the prefix's covered digit end remain unaffected and compatible, while
         *   prefixes that cross or contradict any constraint are rejected.
         */
        fun spansCompatibleWithConstraints(
            spans: List<T9Span>,
            constraints: List<T9Constraint>,
            requireCoverAll: Boolean = true,
        ): Boolean {
            if (constraints.isEmpty()) return true
            val unlocked = spans.filter { it.isUnlockedSpan }
            if (unlocked.isEmpty()) {
                return !requireCoverAll
            }
            for (span in unlocked) {
                for (c in constraints) {
                    if (overlaps(span.startDigit, span.endDigit, c.startDigit, c.endDigit)) {
                        if (span.startDigit != c.startDigit ||
                            span.endDigit != c.endDigit ||
                            !span.syllable.equals(c.syllable, ignoreCase = true)
                        ) {
                            return false
                        }
                    }
                }
            }
            if (requireCoverAll) {
                for (c in constraints) {
                    val matched = unlocked.any {
                        it.startDigit == c.startDigit &&
                            it.endDigit == c.endDigit &&
                            it.syllable.equals(c.syllable, ignoreCase = true)
                    }
                    if (!matched) return false
                }
            } else {
                val maxEnd = unlocked.maxOf { it.endDigit }
                for (c in constraints) {
                    if (c.endDigit <= maxEnd) {
                        val matched = unlocked.any {
                            it.startDigit == c.startDigit &&
                                it.endDigit == c.endDigit &&
                                it.syllable.equals(c.syllable, ignoreCase = true)
                        }
                        if (!matched) return false
                    }
                }
            }
            return true
        }

        /**
         * Builds top-bar T9 syllable pills from the exact full-sentence pool's unlocked spans
         * (`exactSentenceSpansList`, with `#1` at index 0) and computes Shannon entropy per slot.
         */
        fun buildPillSlots(
            lockedCount: Int,
            exactSentenceSpansList: List<List<T9Span>>,
            activeConstraints: List<T9Constraint>,
        ): List<T9PillSlot> {
            val leadSpans = exactSentenceSpansList.firstOrNull()?.filter { it.isUnlockedSpan }.orEmpty()
            if (leadSpans.isEmpty()) return emptyList()
            val pills = ArrayList<T9PillSlot>(leadSpans.size)
            for ((idx, lead) in leadSpans.withIndex()) {
                val locked = activeConstraints.firstOrNull {
                    it.startDigit == lead.startDigit && it.endDigit == lead.endDigit
                }
                val counts = LinkedHashMap<String, Int>()
                for (candSpans in exactSentenceSpansList) {
                    val hit = candSpans.firstOrNull {
                        it.isUnlockedSpan && it.startDigit == lead.startDigit && it.endDigit == lead.endDigit
                    } ?: candSpans.firstOrNull {
                        it.isUnlockedSpan && it.startDigit == lead.startDigit
                    }
                    if (hit != null && hit.syllable.isNotEmpty()) {
                        val key = hit.syllable.lowercase()
                        counts[key] = (counts[key] ?: 0) + 1
                    }
                }
                val total = counts.values.sum()
                var entropy = 0.0
                if (total > 0 && counts.size >= 2) {
                    for (cnt in counts.values) {
                        val p = cnt.toDouble() / total.toDouble()
                        if (p > 0.0) {
                            entropy -= p * (ln(p) / LN2)
                        }
                    }
                }
                pills += T9PillSlot(
                    startDigit = lead.startDigit,
                    endDigit = lead.endDigit,
                    syllable = locked?.syllable ?: lead.syllable,
                    slotOrdinal = lockedCount + idx + 1,
                    isLocked = locked != null,
                    isAmbiguous = locked == null && counts.size >= 2,
                    entropyBits = entropy,
                )
            }
            return pills
        }

        /**
         * Oracle-free default focus selector for entering the expanded T9 panel: picks the
         * unconstrained slot with maximum Shannon entropy `H_i`; falls back to `slot 0` when all
         * slots have `0 bits` entropy.
         */
        fun selectDefaultFocusSlot(pills: List<T9PillSlot>): T9PillSlot? {
            if (pills.isEmpty()) return null
            val bestUnconstrained = pills
                .asSequence()
                .filter { !it.isLocked && it.entropyBits > 1e-6 }
                .maxByOrNull { it.entropyBits }
            return bestUnconstrained ?: pills.first()
        }

        /**
         * Reconciles a previously focused slot `(startDigit, endDigit)` against freshly decoded
         * [pills]: prefers an exact interval match, then snaps to a pill sharing the same
         * `startDigit` (e.g. after undoing a cross-boundary constraint `[0, 3)` back to `[0, 2)`),
         * and otherwise falls back to [selectDefaultFocusSlot] when [fallbackToDefault] is `true`.
         */
        fun reconcileFocusSlot(
            previous: Pair<Int, Int>?,
            pills: List<T9PillSlot>,
            fallbackToDefault: Boolean = true,
        ): T9PillSlot? {
            if (pills.isEmpty()) return null
            if (previous != null) {
                pills.firstOrNull { it.startDigit == previous.first && it.endDigit == previous.second }
                    ?.let { return it }
                pills.firstOrNull { it.startDigit == previous.first }
                    ?.let { return it }
            }
            return if (fallbackToDefault) selectDefaultFocusSlot(pills) else null
        }

        /**
         * Reconciles [CollapsedRailTarget] against freshly decoded [pills], snapping stale
         * cross-boundary intervals and refreshing `slotOrdinal` (e.g. after partial prefix commit)
         * or returning [CollapsedRailTarget.Slot0Prefix] if the slot no longer exists.
         */
        fun reconcileCollapsedRailTarget(
            previous: CollapsedRailTarget,
            pills: List<T9PillSlot>,
        ): CollapsedRailTarget {
            val slot = previous as? CollapsedRailTarget.SlotInterval ?: return CollapsedRailTarget.Slot0Prefix
            val matched = reconcileFocusSlot(
                previous = slot.startDigit to slot.endDigit,
                pills = pills,
                fallbackToDefault = false,
            ) ?: return CollapsedRailTarget.Slot0Prefix
            return CollapsedRailTarget.SlotInterval(
                startDigit = matched.startDigit,
                endDigit = matched.endDigit,
                slotOrdinal = matched.slotOrdinal,
            )
        }

        /**
         * Pure 0ms optimistic full-pool filter for applying a T9 slot constraint:
         * - Requires at least one surviving exact full-sentence candidate (`!isExtra && !isTailCompletion && consumed == 0`)
         *   so Tier-1 tail completions NEVER hijack `#1` or blank out the screen during out-of-pool rescue.
         * - Returns `null` when zero exact sentences survive (caller keeps previous frame until async
         *   `decodeT9Constrained` lands).
         */
        fun <T> filterOptimisticPool(
            candidates: List<T>,
            constraints: List<T9Constraint>,
            isExtra: (T) -> Boolean,
            isTailCompletion: (T) -> Boolean,
            consumedOf: (T) -> Int,
            spansOf: (T) -> List<T9Span>,
            clearLowConfidence: (T) -> T,
        ): List<T>? {
            if (constraints.isEmpty()) return null
            val exactSentences = ArrayList<T>()
            val tailSentences = ArrayList<T>()
            val prefixes = ArrayList<T>()
            for (c in candidates) {
                if (isExtra(c)) continue
                val consumed = consumedOf(c)
                val spans = spansOf(c)
                if (consumed == 0) {
                    if (spansCompatibleWithConstraints(spans, constraints, requireCoverAll = true)) {
                        if (isTailCompletion(c)) {
                            tailSentences += clearLowConfidence(c)
                        } else {
                            exactSentences += clearLowConfidence(c)
                        }
                    }
                } else if (spans.isEmpty() || spansCompatibleWithConstraints(spans, constraints, requireCoverAll = false)) {
                    prefixes += c
                }
            }
            if (exactSentences.isEmpty()) return null
            val out = ArrayList<T>(exactSentences.size + tailSentences.size + prefixes.size)
            out.addAll(exactSentences)
            out.addAll(tailSentences)
            out.addAll(prefixes)
            return out
        }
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
    val restoreT9Constraints: List<T9Constraint> = emptyList(),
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
