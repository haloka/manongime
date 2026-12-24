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
    fun autoReplaceUndoBufferRestoresDoubleSpacePeriodWithinTtlAndBlocksRepeat() {
        val buf = AutoReplaceUndoBuffer()
        assertFalse(buf.hasPending)

        // Works unconditionally (Iron Rule #6), independent of the optional pinyin-restore toggle.
        buf.record(committedText = ". ", restoreLiteralText = " ", nowMs = 1_000L)
        assertTrue(buf.hasPending)

        // Within 2000 ms TTL with matching suffix -> reverses ". " back to " ".
        val undone = buf.consumeIfMatching(textBeforeCursor = "Hello world. ", nowMs = 3_000L, isRepeat = false)
        assertNotNull(undone)
        assertEquals(". ", undone!!.committedText)
        assertEquals(" ", undone.restoreLiteralText)
        assertFalse(buf.hasPending)

        // Second tap must not re-fire.
        assertNull(buf.consumeIfMatching(textBeforeCursor = "Hello world. ", nowMs = 3_010L, isRepeat = false))

        // Expired after 2000 ms -> refused and cleared.
        buf.record(committedText = ". ", restoreLiteralText = " ", nowMs = 5_000L)
        assertNull(buf.consumeIfMatching(textBeforeCursor = "Hello. ", nowMs = 7_001L, isRepeat = false))
        assertFalse(buf.hasPending)

        // Long-press repeat -> refused and cleared.
        buf.record(committedText = ". ", restoreLiteralText = " ", nowMs = 8_000L)
        assertNull(buf.consumeIfMatching(textBeforeCursor = "Hello. ", nowMs = 8_200L, isRepeat = true))
        assertFalse(buf.hasPending)

        // Cursor moved / text changed -> refused and cleared.
        buf.record(committedText = ". ", restoreLiteralText = " ", nowMs = 9_000L)
        assertNull(buf.consumeIfMatching(textBeforeCursor = "Hello world", nowMs = 9_100L, isRepeat = false))
        assertFalse(buf.hasPending)
    }

    @Test
    fun composedUndoBufferDisabledByDefaultAndBlockedInSensitiveFields() {
        val buf = ComposedUndoBuffer()
        val snap = ComposedUndoSnapshot(
            committedText = "你好",
            restoreComposing26 = "nihao",
            recordedAtMs = 1_000L,
        )

        // Disabled (default OFF): refuses to record.
        buf.record(snap, enabled = false, isSensitiveInput = false)
        assertFalse(buf.hasPending)

        // Sensitive input (SAFE-001: password or incognito): refuses to record even when enabled.
        buf.record(snap, enabled = true, isSensitiveInput = true)
        assertFalse(buf.hasPending)

        // Even if recorded before entering sensitive field, consume refuses when sensitive or disabled.
        buf.record(snap, enabled = true, isSensitiveInput = false)
        assertTrue(buf.hasPending)
        assertNull(buf.consumeIfMatching("你好", nowMs = 1_100L, enabled = true, isSensitiveInput = true))
        assertFalse(buf.hasPending)

        buf.record(snap, enabled = true, isSensitiveInput = false)
        assertNull(buf.consumeIfMatching("你好", nowMs = 1_100L, enabled = false, isSensitiveInput = false))
        assertFalse(buf.hasPending)
    }

    @Test
    fun composedUndoBufferEnforces2sTtlRepeatGuardAndRestoresT9Display() {
        val buf = ComposedUndoBuffer()

        // 26-key restore within 2s window
        buf.record(
            ComposedUndoSnapshot(committedText = "你好", restoreComposing26 = "nihao", recordedAtMs = 1_000L),
            enabled = true,
            isSensitiveInput = false,
        )
        val restored26 = buf.consumeIfMatching("今天你好", nowMs = 2_900L, enabled = true, isSensitiveInput = false)
        assertNotNull(restored26)
        assertEquals("nihao", restored26!!.restoreComposing26)
        assertTrue(restored26.restoresComposition)

        // T9 restore preserves locked syllables, locked digits, remaining digits, and exact pinyinDisplay.
        buf.record(
            ComposedUndoSnapshot(
                committedText = "去理发",
                restoreT9LockedSyllables = listOf("qu"),
                restoreT9LockedDigits = listOf("78"),
                restoreT9Digits = "5432",
                restoreT9PinyinDisplay = "qu'li'fa",
                recordedAtMs = 5_000L,
            ),
            enabled = true,
            isSensitiveInput = false,
        )
        val restoredT9 = buf.consumeIfMatching("去理发", nowMs = 6_500L, enabled = true, isSensitiveInput = false)
        assertNotNull(restoredT9)
        assertEquals(listOf("qu"), restoredT9!!.restoreT9LockedSyllables)
        assertEquals(listOf("78"), restoredT9.restoreT9LockedDigits)
        assertEquals("5432", restoredT9.restoreT9Digits)
        assertEquals("qu'li'fa", restoredT9.restoreT9PinyinDisplay)

        // Exceeds 2000 ms TTL -> normal delete instead of restoring pinyin.
        buf.record(
            ComposedUndoSnapshot(committedText = "测试", restoreComposing26 = "ceshi", recordedAtMs = 10_000L),
            enabled = true,
            isSensitiveInput = false,
        )
        assertNull(buf.consumeIfMatching("测试", nowMs = 12_001L, enabled = true, isSensitiveInput = false))
        assertFalse(buf.hasPending)

        // Long-press repeat delete -> never explodes committed word back into pinyin.
        buf.record(
            ComposedUndoSnapshot(committedText = "测试", restoreComposing26 = "ceshi", recordedAtMs = 20_000L),
            enabled = true,
            isSensitiveInput = false,
        )
        assertNull(buf.consumeIfMatching("测试", nowMs = 20_300L, enabled = true, isSensitiveInput = false, isRepeat = true))
        assertFalse(buf.hasPending)

        // Cursor moved away -> refused and cleared.
        buf.record(
            ComposedUndoSnapshot(committedText = "测试", restoreComposing26 = "ceshi", recordedAtMs = 30_000L),
            enabled = true,
            isSensitiveInput = false,
        )
        assertNull(buf.consumeIfMatching("光标已移动", nowMs = 30_100L, enabled = true, isSensitiveInput = false))
        assertFalse(buf.hasPending)
        assertNull(buf.consumeIfMatching("测试", nowMs = 30_150L, enabled = true, isSensitiveInput = false))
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
