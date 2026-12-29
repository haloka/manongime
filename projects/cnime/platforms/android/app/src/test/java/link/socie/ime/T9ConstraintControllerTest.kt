package link.socie.ime

import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNotNull
import org.junit.Assert.assertTrue
import org.junit.Test

class T9ConstraintControllerTest {

    @Test
    fun constraintStackingOverlappingReplacementAndRemoval() {
        val ctrl = T9ConstraintController()
        assertTrue(ctrl.isEmpty)
        assertFalse(ctrl.justConstrained)

        // Apply first constraint on slot 3 [5, 7) = "ci"
        assertTrue(ctrl.applyConstraint(5, 7, " CI "))
        assertTrue(ctrl.justConstrained)
        assertEquals(listOf(T9Constraint(5, 7, "ci")), ctrl.activeConstraints)

        // Duplicate application is a no-op
        assertFalse(ctrl.applyConstraint(5, 7, "ci"))

        // Stack a non-overlapping constraint on slot 4 [7, 9) = "ku"
        assertTrue(ctrl.applyConstraint(7, 9, "ku"))
        assertEquals(
            listOf(T9Constraint(5, 7, "ci"), T9Constraint(7, 9, "ku")),
            ctrl.activeConstraints,
        )

        // Switching sibling in same interval replaces [7, 9) while keeping [5, 7)
        assertTrue(ctrl.applyConstraint(7, 9, "lu"))
        assertEquals(
            listOf(T9Constraint(5, 7, "ci"), T9Constraint(7, 9, "lu")),
            ctrl.activeConstraints,
        )

        // Cross-boundary replacement [5, 8) = "chx" replaces both overlapping [5, 7) and [7, 9)
        assertTrue(ctrl.applyConstraint(5, 8, "chx"))
        assertEquals(listOf(T9Constraint(5, 8, "chx")), ctrl.activeConstraints)

        // Explicit removal clears overlapping constraint and disables single-tap Backspace undo
        assertTrue(ctrl.removeConstraintOverlapping(5, 8))
        assertTrue(ctrl.isEmpty)
        assertFalse(ctrl.justConstrained)
        assertFalse(ctrl.undoLastConstraintIfJustConstrained(isRepeat = false))
    }

    @Test
    fun singleTapBackspaceAtomicallyUndoesLatestConstraintWhileRepeatDoesNot() {
        val ctrl = T9ConstraintController()
        assertTrue(ctrl.applyConstraint(5, 7, "ci"))
        assertTrue(ctrl.applyConstraint(7, 9, "ku"))
        assertTrue(ctrl.justConstrained)

        // Single-tap Backspace (isRepeat = false) atomically restores previous snapshot [(5, 7, "ci")].
        assertTrue(ctrl.undoLastConstraintIfJustConstrained(isRepeat = false))
        assertEquals(listOf(T9Constraint(5, 7, "ci")), ctrl.activeConstraints)
        assertFalse(ctrl.justConstrained)

        // Immediate second tap does NOT pop another constraint (normal digit backspace resumes).
        assertFalse(ctrl.undoLastConstraintIfJustConstrained(isRepeat = false))
        assertEquals(listOf(T9Constraint(5, 7, "ci")), ctrl.activeConstraints)

        // Held Backspace repeat (isRepeat = true) must NEVER undo constraint and clears guard.
        assertTrue(ctrl.applyConstraint(7, 9, "lu"))
        assertTrue(ctrl.justConstrained)
        assertFalse(ctrl.undoLastConstraintIfJustConstrained(isRepeat = true))
        assertFalse(ctrl.justConstrained)
        assertEquals(
            listOf(T9Constraint(5, 7, "ci"), T9Constraint(7, 9, "lu")),
            ctrl.activeConstraints,
        )
    }

    @Test
    fun coordinateShiftsPreserveConstraintsAcrossPrefixCommitLockUnlockAndTrim() {
        val ctrl = T9ConstraintController()
        // Example: 9 pure digits with constraints on [2, 5) = "chu" and [7, 9) = "ku"
        assertTrue(ctrl.applyConstraint(2, 5, "chu"))
        assertTrue(ctrl.applyConstraint(7, 9, "ku"))

        // Leading 5 pure digits consumed (e.g. picking 2-char prefix "基础" covering 5 digits):
        // [2, 5) is consumed and dropped, [7, 9) shifts left by -5 to [2, 4).
        val dDrop = T9ConstraintController.countPureT9Digits("54'248")
        assertEquals(5, dDrop)
        ctrl.onLeadingDigitsConsumed(dDrop)
        assertEquals(listOf(T9Constraint(2, 4, "ku")), ctrl.activeConstraints)
        assertFalse(ctrl.justConstrained)

        // Unlocking a 2-digit prefix ("54'") prepends +2 pure digits -> [2, 4) shifts right to [4, 6).
        val dAdd = T9ConstraintController.countPureT9Digits("54'")
        assertEquals(2, dAdd)
        ctrl.onLeadingDigitsPrepended(dAdd)
        assertEquals(listOf(T9Constraint(4, 6, "ku")), ctrl.activeConstraints)

        // Add an earlier constraint [0, 2) = "ji", then trim total pure digits to 5:
        // [4, 6) exceeds 5 and is dropped, [0, 2) stays intact.
        assertTrue(ctrl.applyConstraint(0, 2, "ji"))
        ctrl.onDigitsTrimmedTo(5)
        assertEquals(listOf(T9Constraint(0, 2, "ji")), ctrl.activeConstraints)
    }

    @Test
    fun spansCompatibilityFiltersSentencesAndConflictingPrefixesAccurately() {
        val constraintKu = listOf(T9Constraint(7, 9, "ku"))
        val sentenceKu = listOf(
            T9Span(0, 2, "ji"),
            T9Span(2, 5, "chu"),
            T9Span(5, 7, "ci"),
            T9Span(7, 9, "ku"),
        )
        val sentenceJu = listOf(
            T9Span(0, 2, "ji"),
            T9Span(2, 5, "chu"),
            T9Span(5, 7, "ci"),
            T9Span(7, 9, "ju"),
        )
        val misSegmented = listOf(
            T9Span(0, 3, "jia"),
            T9Span(3, 7, "huai"),
            T9Span(7, 9, "ju"),
        )

        assertTrue(T9ConstraintController.spansCompatibleWithConstraints(sentenceKu, constraintKu, requireCoverAll = true))
        assertFalse(T9ConstraintController.spansCompatibleWithConstraints(sentenceJu, constraintKu, requireCoverAll = true))
        assertFalse(T9ConstraintController.spansCompatibleWithConstraints(misSegmented, constraintKu, requireCoverAll = true))

        // Prefix [0, 5) ("ji chu") does not overlap [7, 9) = "ku" -> compatible!
        val prefixJiChu = listOf(T9Span(0, 2, "ji"), T9Span(2, 5, "chu"))
        assertTrue(T9ConstraintController.spansCompatibleWithConstraints(prefixJiChu, constraintKu, requireCoverAll = false))

        // Prefix [0, 4) ("ji ci") contradicts constraint [2, 5) = "chu" -> rejected!
        val constraintChu = listOf(T9Constraint(2, 5, "chu"))
        val prefixJiCi = listOf(T9Span(0, 2, "ji"), T9Span(2, 4, "ci"))
        assertFalse(T9ConstraintController.spansCompatibleWithConstraints(prefixJiCi, constraintChu, requireCoverAll = false))

        // Prefix [0, 3) ("jia") crosses constraint [2, 5) = "chu" -> rejected!
        val prefixJia = listOf(T9Span(0, 3, "jia"))
        assertFalse(T9ConstraintController.spansCompatibleWithConstraints(prefixJia, constraintChu, requireCoverAll = false))

        // Prefix covering locked syllable only (0..0) stays compatible with downstream constraints.
        val lockedOnlyPrefix = listOf(T9Span(0, 0, "ji"))
        assertTrue(T9ConstraintController.spansCompatibleWithConstraints(lockedOnlyPrefix, constraintKu, requireCoverAll = false))
    }

    @Test
    fun buildPillSlotsAndOracleFreeMaxEntropySelectorTargetsDivergentSlot() {
        val pool = listOf(
            listOf(T9Span(0, 2, "ji"), T9Span(2, 5, "chu"), T9Span(5, 7, "ci"), T9Span(7, 9, "ju")),
            listOf(T9Span(0, 2, "ji"), T9Span(2, 5, "chu"), T9Span(5, 7, "bi"), T9Span(7, 9, "lv")),
            listOf(T9Span(0, 2, "ji"), T9Span(2, 5, "chu"), T9Span(5, 7, "bi"), T9Span(7, 9, "lu")),
            listOf(T9Span(0, 2, "ji"), T9Span(2, 5, "chu"), T9Span(5, 7, "ci"), T9Span(7, 9, "ku")),
        )

        val pills = T9ConstraintController.buildPillSlots(
            lockedCount = 0,
            exactSentenceSpansList = pool,
            activeConstraints = emptyList(),
        )
        assertEquals(4, pills.size)
        // Slot 0 & 1 have 0 entropy; slot 2 has 1.0 bit (ci/bi); slot 3 has 2.0 bits (ju/lv/lu/ku).
        assertFalse(pills[0].isAmbiguous)
        assertFalse(pills[1].isAmbiguous)
        assertTrue(pills[2].isAmbiguous)
        assertTrue(pills[3].isAmbiguous)
        assertEquals(0.0, pills[0].entropyBits, 1e-6)
        assertEquals(1.0, pills[2].entropyBits, 1e-6)
        assertEquals(2.0, pills[3].entropyBits, 1e-6)

        val autoFocus = T9ConstraintController.selectDefaultFocusSlot(pills)
        assertNotNull(autoFocus)
        assertEquals(4, autoFocus!!.slotOrdinal)
        assertEquals(7, autoFocus.startDigit)
        assertEquals(9, autoFocus.endDigit)

        // Once slot 4 is locked, oracle-free selector targets the next highest unconstrained slot (slot 3).
        val pillsWithLock = T9ConstraintController.buildPillSlots(
            lockedCount = 0,
            exactSentenceSpansList = pool,
            activeConstraints = listOf(T9Constraint(7, 9, "ku")),
        )
        assertTrue(pillsWithLock[3].isLocked)
        assertFalse(pillsWithLock[3].isAmbiguous)
        assertEquals("ku", pillsWithLock[3].syllable)
        val nextFocus = T9ConstraintController.selectDefaultFocusSlot(pillsWithLock)
        assertEquals(3, nextFocus!!.slotOrdinal)

        // Zero-entropy pool falls back cleanly to slot 0.
        val zeroEntropy = T9ConstraintController.buildPillSlots(
            lockedCount = 1,
            exactSentenceSpansList = listOf(listOf(T9Span(0, 3, "chu"), T9Span(3, 5, "ku"))),
            activeConstraints = emptyList(),
        )
        val fallbackFocus = T9ConstraintController.selectDefaultFocusSlot(zeroEntropy)
        assertEquals(2, fallbackFocus!!.slotOrdinal) // 1 locked + first unlocked slot = ordinal 2
        assertEquals(0, fallbackFocus.startDigit)
    }

    @Test
    fun customPhraseStoreMatchT9FiltersByActiveSlotConstraints() {
        var phrases = emptyList<CustomPhrase>()
        phrases = CustomPhraseStore.upsert(phrases, "jichuciju", "自定义旧词", rank = 1)
        phrases = CustomPhraseStore.upsert(phrases, "jichuciku", "自定义词库", rank = 2)
        val index = CustomPhraseStore.buildT9Index(phrases)

        // Without constraints, both match the same 9-digit T9 sequence.
        val unconstrained = CustomPhraseStore.matchT9(phrases, emptyList(), "542482458", index)
        assertEquals(listOf("自定义旧词", "自定义词库"), unconstrained.map { it.text })

        // With constraint [7, 9) = "ku", conflicting custom phrase is filtered out (SA-185-04).
        val constrained = CustomPhraseStore.matchT9(
            phrases,
            emptyList(),
            "542482458",
            index,
            constraints = listOf(T9Constraint(7, 9, "ku")),
        )
        assertEquals(listOf("自定义词库"), constrained.map { it.text })

        // Combined with locked leading syllable ["ji"] and remaining digits "248'2458":
        // unlocked abbr is "chuciku", so [5, 7) = "ku" matches cleanly.
        val lockedAndConstrained = CustomPhraseStore.matchT9(
            phrases,
            listOf("ji"),
            "248'2458",
            index,
            constraints = listOf(T9Constraint(5, 7, "ku")),
        )
        assertEquals(listOf("自定义词库"), lockedAndConstrained.map { it.text })
    }

    @Test
    fun focusSlotAndCollapsedRailReconcileCleanlyAfterCrossBoundaryUndoAndResegmentation() {
        val freshPills = listOf(
            T9PillSlot(0, 2, "ji", slotOrdinal = 1, isLocked = false, isAmbiguous = false, entropyBits = 0.0),
            T9PillSlot(2, 5, "chu", slotOrdinal = 2, isLocked = false, isAmbiguous = false, entropyBits = 0.0),
            T9PillSlot(5, 7, "ci", slotOrdinal = 3, isLocked = false, isAmbiguous = true, entropyBits = 1.0),
            T9PillSlot(7, 9, "ju", slotOrdinal = 4, isLocked = false, isAmbiguous = true, entropyBits = 1.8),
        )

        // 1) After releasing cross-boundary constraint [0, 3) ("jia"), previous focus (0, 3) snaps
        //    cleanly to the refreshed [0, 2) pill sharing startDigit == 0 (no ghost [0, 3) rail!).
        val snappedExpanded = T9ConstraintController.reconcileFocusSlot(0 to 3, freshPills, fallbackToDefault = true)
        assertNotNull(snappedExpanded)
        assertEquals(0, snappedExpanded!!.startDigit)
        assertEquals(2, snappedExpanded.endDigit)
        assertEquals(1, snappedExpanded.slotOrdinal)

        val snappedCollapsed = T9ConstraintController.reconcileCollapsedRailTarget(
            CollapsedRailTarget.SlotInterval(0, 3, slotOrdinal = 1),
            freshPills,
        )
        assertEquals(CollapsedRailTarget.SlotInterval(0, 2, slotOrdinal = 1), snappedCollapsed)

        // 2) If previous startDigit no longer exists after re-segmentation (e.g. startDigit = 3),
        //    expanded focus falls back to max-entropy default slot (7, 9) and collapsed rail resets to Slot0Prefix.
        val fallbackExpanded = T9ConstraintController.reconcileFocusSlot(3 to 7, freshPills, fallbackToDefault = true)
        assertEquals(7, fallbackExpanded!!.startDigit)
        assertEquals(9, fallbackExpanded.endDigit)
        assertEquals(
            CollapsedRailTarget.Slot0Prefix,
            T9ConstraintController.reconcileCollapsedRailTarget(
                CollapsedRailTarget.SlotInterval(3, 7, slotOrdinal = 2),
                freshPills,
            ),
        )

        // 3) After partial prefix commit left-shifted (7, 9, ordinal=4) -> (2, 4, stale ordinal=4),
        //    reconciliation against post-prefix pills refreshes slotOrdinal cleanly to 2 (P2 #8).
        val postPrefixPills = listOf(
            T9PillSlot(0, 2, "ci", slotOrdinal = 1, isLocked = false, isAmbiguous = true, entropyBits = 1.0),
            T9PillSlot(2, 4, "ku", slotOrdinal = 2, isLocked = true, isAmbiguous = false, entropyBits = 0.0),
        )
        val refreshedCollapsed = T9ConstraintController.reconcileCollapsedRailTarget(
            CollapsedRailTarget.SlotInterval(2, 4, slotOrdinal = 4),
            postPrefixPills,
        )
        assertEquals(CollapsedRailTarget.SlotInterval(2, 4, slotOrdinal = 2), refreshedCollapsed)
    }

    @Test
    fun optimisticPoolFilterNeverAllowsTailCompletionToHijackTop1OnOutOfPoolRescue() {
        data class MockCand(
            val text: String,
            val consumed: Int,
            val extra: Boolean = false,
            val tail: Boolean = false,
            val lowConf: Boolean = false,
            val spans: List<T9Span> = emptyList(),
        )

        val constraintKu = listOf(T9Constraint(7, 9, "ku"))
        val poolWithOnlyTailMatch = listOf(
            MockCand(
                text = "基础此举",
                consumed = 0,
                tail = false,
                spans = listOf(T9Span(0, 2, "ji"), T9Span(2, 5, "chu"), T9Span(5, 7, "ci"), T9Span(7, 9, "ju")),
            ),
            MockCand(
                text = "基础词库建",
                consumed = 0,
                tail = true, // Tier-1 tail completion matching [7, 9) = "ku"
                spans = listOf(T9Span(0, 2, "ji"), T9Span(2, 5, "chu"), T9Span(5, 7, "ci"), T9Span(7, 9, "ku")),
            ),
            MockCand(
                text = "基础",
                consumed = 5,
                spans = listOf(T9Span(0, 2, "ji"), T9Span(2, 5, "chu")),
            ),
        )

        // Zero exact full sentences match -> MUST return null so caller keeps previous frame without flashing blank or promoting tail completion!
        val outOfPool = T9ConstraintController.filterOptimisticPool(
            candidates = poolWithOnlyTailMatch,
            constraints = constraintKu,
            isExtra = { it.extra },
            isTailCompletion = { it.tail },
            consumedOf = { it.consumed },
            spansOf = { it.spans },
            clearLowConfidence = { it.copy(lowConf = false) },
        )
        assertEquals(null, outOfPool)

        // When a soft-folded exact full sentence matches, it becomes #1 with lowConf cleared,
        // ahead of tail completions and compatible prefixes (conflicting prefixes dropped).
        val poolWithFoldedExact = poolWithOnlyTailMatch + listOf(
            MockCand(
                text = "基础词库",
                consumed = 0,
                tail = false,
                lowConf = true,
                spans = listOf(T9Span(0, 2, "ji"), T9Span(2, 5, "chu"), T9Span(5, 7, "ci"), T9Span(7, 9, "ku")),
            ),
            MockCand(
                text = "加坏疽前缀",
                consumed = 9,
                spans = listOf(T9Span(0, 3, "jia"), T9Span(3, 7, "huai"), T9Span(7, 9, "ju")),
            ),
        )
        val inPool = T9ConstraintController.filterOptimisticPool(
            candidates = poolWithFoldedExact,
            constraints = constraintKu,
            isExtra = { it.extra },
            isTailCompletion = { it.tail },
            consumedOf = { it.consumed },
            spansOf = { it.spans },
            clearLowConfidence = { it.copy(lowConf = false) },
        )
        assertNotNull(inPool)
        assertEquals(listOf("基础词库", "基础词库建", "基础"), inPool!!.map { it.text })
        assertFalse(inPool[0].lowConf)
    }
}
