package link.socie.ime

import org.junit.Assert.assertEquals
import org.junit.Test

class T9DisplayStateTest {

    @Test
    fun appendDigitsOptimisticallyStitchesWithoutFlashingRawDigits() {
        val state = T9DisplayState()
        assertEquals("78", state.displayFor(emptyList(), "78"))

        state.onDecodeResult(emptyList(), "7854", "qu'li")
        assertEquals("qu'li", state.displayFor(emptyList(), "7854"))
        // Typing next digit '3' appends optimistically onto "qu'li", never flashing "78543".
        assertEquals("qu'li3", state.displayFor(emptyList(), "78543"))
        assertEquals("qu'li32", state.displayFor(emptyList(), "785432"))

        // Trailing separator aligns cleanly without duplicating apostrophes.
        assertEquals("qu'li'", state.displayFor(emptyList(), "7854'"))
        state.onDecodeResult(emptyList(), "78'", "qu'")
        assertEquals("qu'", state.displayFor(emptyList(), "78'"))
        assertEquals("qu'5", state.displayFor(emptyList(), "78'5"))
    }

    @Test
    fun backspaceImmediatelyTrimsDeletedCharsWithZeroLingeringResidue() {
        val state = T9DisplayState()
        state.onDecodeResult(emptyList(), "785432", "qu'li'fa")

        // Single backspace drops 'a' immediately without reverting to "78543".
        assertEquals("qu'li'f", state.displayFor(emptyList(), "78543"))
        // Rapid second backspace before decode completes drops 'f' and dangling apostrophe.
        assertEquals("qu'li", state.displayFor(emptyList(), "7854"))
        // Deleting all digits returns empty string.
        assertEquals("", state.displayFor(emptyList(), ""))

        // Deleting a trailing separator removes only the separator.
        state.onDecodeResult(emptyList(), "78'", "qu'")
        assertEquals("qu", state.displayFor(emptyList(), "78"))

        // Deleting a digit right after a separator keeps the separator aligned.
        state.onDecodeResult(emptyList(), "78'5", "qu'j")
        assertEquals("qu'", state.displayFor(emptyList(), "78'"))
    }

    @Test
    fun backspaceFallsBackCleanlyWhenDecodedDisplayWasTailCompletion() {
        val state = T9DisplayState()
        // 6 digits decoded to a 7-letter tail-completion display: letter count != digit count.
        state.onDecodeResult(emptyList(), "785432", "pu'ji'dao")
        // Backspace must NEVER leave stale 'o'/'a' behind; falls back cleanly to remaining digits.
        assertEquals("78543", state.displayFor(emptyList(), "78543"))
    }

    @Test
    fun lockingSyllableStitchesOptimisticallyAndProtectsLockedPrefix() {
        val state = T9DisplayState()
        state.onSyllableLocked(listOf("qu"), "5432")
        assertEquals("qu'5432", state.displayFor(listOf("qu"), "5432"))
        assertEquals("qu'54326", state.displayFor(listOf("qu"), "54326"))

        // Locking with remaining digits stitches cleanly; backspacing to empty matches Rust "qu" (no trailing ').
        state.onDecodeResult(listOf("qu"), "5432", "qu'li'fa")
        assertEquals("qu'li'f", state.displayFor(listOf("qu"), "543"))
        assertEquals("qu'li", state.displayFor(listOf("qu"), "54"))
        assertEquals("qu", state.displayFor(listOf("qu"), ""))

        // Locking with no remaining digits displays "qu" (no synthetic trailing '), and next digit adds separator.
        state.onSyllableLocked(listOf("qu"), "")
        assertEquals("qu", state.displayFor(listOf("qu"), ""))
        assertEquals("qu'5", state.displayFor(listOf("qu"), "5"))

        // Unlocking / changing locked syllables falls back cleanly to the new locked head + digits.
        assertEquals("785432", state.displayFor(emptyList(), "785432"))

        // Clearing resets everything cleanly.
        state.clear()
        assertEquals("", state.displayFor(emptyList(), ""))
        assertEquals("78", state.displayFor(emptyList(), "78"))
    }
}
