package link.socie.ime

import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNotNull
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Test

class ImeEditingHelpersTest {

    @Test
    fun heightPresetsScaleMonotonically() {
        val compact = KeyHeightPreset.factorFor(KeyHeightPreset.COMPACT)
        val normal = KeyHeightPreset.factorFor(KeyHeightPreset.NORMAL)
        val comfortable = KeyHeightPreset.factorFor(KeyHeightPreset.COMFORTABLE)
        assertTrue(compact < normal)
        assertTrue(normal < comfortable)
        assertEquals(1.0f, normal, 0.0001f)
        assertEquals(1.0f, KeyHeightPreset.factorFor(99), 0.0001f)
        assertEquals(3, KeyHeightPreset.NAMES.size)
    }

    @Test
    fun undoBufferRestores26KeyCommitWhenSuffixMatches() {
        val buf = UndoCommitBuffer()
        assertFalse(buf.hasPending)

        buf.record(UndoCommitSnapshot(committedText = "你好", restoreComposing26 = "nihao"))
        assertTrue(buf.hasPending)

        val undone = buf.consumeIfMatching("今天你好")
        assertNotNull(undone)
        assertEquals("你好", undone!!.committedText)
        assertEquals("nihao", undone.restoreComposing26)
        assertTrue(undone.restoresComposition)
        assertFalse(buf.hasPending)

        // Second backspace must not re-fire.
        assertNull(buf.consumeIfMatching("今天你好"))
    }

    @Test
    fun undoBufferRestoresT9SyllablesAndDigits() {
        val buf = UndoCommitBuffer()
        buf.record(
            UndoCommitSnapshot(
                committedText = "你好",
                restoreT9LockedSyllables = listOf("ni"),
                restoreT9LockedDigits = listOf("64"),
                restoreT9Digits = "426",
            ),
        )
        val undone = buf.consumeIfMatching("你好")
        assertNotNull(undone)
        assertEquals(listOf("ni"), undone!!.restoreT9LockedSyllables)
        assertEquals(listOf("64"), undone.restoreT9LockedDigits)
        assertEquals("426", undone.restoreT9Digits)
        assertTrue(undone.restoresComposition)
    }

    @Test
    fun undoBufferRefusesAndClearsWhenCursorTextChanged() {
        val buf = UndoCommitBuffer()
        buf.record(UndoCommitSnapshot(committedText = "测试", restoreComposing26 = "ceshi"))

        assertNull(buf.consumeIfMatching("光标已移动到别处"))
        assertFalse(buf.hasPending)
        // Even if text later matches, stale snapshot stays cleared.
        assertNull(buf.consumeIfMatching("测试"))
    }

    @Test
    fun undoBufferSupportsLiteralRestoreForDoubleSpacePeriod() {
        val buf = UndoCommitBuffer()
        buf.record(UndoCommitSnapshot(committedText = ". ", restoreLiteralText = " "))
        val undone = buf.consumeIfMatching("Hello world. ")
        assertNotNull(undone)
        assertFalse(undone!!.restoresComposition)
        assertEquals(" ", undone.restoreLiteralText)
    }

    @Test
    fun undoBufferIgnoresEmptyCommit() {
        val buf = UndoCommitBuffer()
        buf.record(UndoCommitSnapshot(committedText = "", restoreComposing26 = "abc"))
        assertFalse(buf.hasPending)
    }

    @Test
    fun doubleSpacePeriodTriggersOnlyAfterAsciiWordWithinWindow() {
        assertTrue(DoubleSpacePeriodHelper.shouldTrigger(nowMs = 1_200L, lastSpaceMs = 1_000L, textBeforeCursor = "hello "))
        assertTrue(DoubleSpacePeriodHelper.shouldTrigger(nowMs = 1_450L, lastSpaceMs = 1_000L, textBeforeCursor = "v2 "))
        assertTrue(DoubleSpacePeriodHelper.shouldTrigger(nowMs = 1_100L, lastSpaceMs = 1_000L, textBeforeCursor = "(ok) "))

        // Outside time window or zero timestamp
        assertFalse(DoubleSpacePeriodHelper.shouldTrigger(nowMs = 1_500L, lastSpaceMs = 1_000L, textBeforeCursor = "hello "))
        assertFalse(DoubleSpacePeriodHelper.shouldTrigger(nowMs = 1_100L, lastSpaceMs = 0L, textBeforeCursor = "hello "))

        // Must not trigger after punctuation, double spaces, newline, or Chinese characters
        assertFalse(DoubleSpacePeriodHelper.shouldTrigger(nowMs = 1_100L, lastSpaceMs = 1_000L, textBeforeCursor = "hello. "))
        assertFalse(DoubleSpacePeriodHelper.shouldTrigger(nowMs = 1_100L, lastSpaceMs = 1_000L, textBeforeCursor = "hello  "))
        assertFalse(DoubleSpacePeriodHelper.shouldTrigger(nowMs = 1_100L, lastSpaceMs = 1_000L, textBeforeCursor = " "))
        assertFalse(DoubleSpacePeriodHelper.shouldTrigger(nowMs = 1_100L, lastSpaceMs = 1_000L, textBeforeCursor = "你好 "))
    }
}
