package link.socie.ime

import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertTrue
import org.junit.Test

class InlineComposingTrackerTest {

    @Test
    fun syncEmitsMinimalSetAndNoOpOnDuplicateDisplay() {
        val tracker = InlineComposingTracker()
        assertFalse(tracker.active)

        val first = tracker.sync("n", allowed = true, nowMs = 1000L)
        assertEquals(InlineComposingTracker.SyncAction.Set("n"), first)
        assertTrue(tracker.active)
        assertEquals("n", tracker.text)

        // Identical display text avoids redundant InputConnection IPC.
        assertEquals(InlineComposingTracker.SyncAction.None, tracker.sync("n", allowed = true, nowMs = 1010L))

        val upgraded = tracker.sync("ni'hao", allowed = true, nowMs = 1020L)
        assertEquals(InlineComposingTracker.SyncAction.Set("ni'hao"), upgraded)
        assertEquals("ni'hao", tracker.text)
    }

    @Test
    fun clearingOrDisablingEmitsClearExactlyOnce() {
        val tracker = InlineComposingTracker()
        assertEquals(InlineComposingTracker.SyncAction.None, tracker.sync("", allowed = true, nowMs = 100L))

        tracker.sync("nihao", allowed = true, nowMs = 200L)
        assertEquals(InlineComposingTracker.SyncAction.Clear, tracker.sync("", allowed = true, nowMs = 250L))
        assertFalse(tracker.active)
        assertEquals("", tracker.text)
        assertEquals(InlineComposingTracker.SyncAction.None, tracker.sync("", allowed = true, nowMs = 260L))

        // Toggling setting off or entering password/emoji search clears active span cleanly.
        tracker.sync("ma'nong", allowed = true, nowMs = 300L)
        assertEquals(InlineComposingTracker.SyncAction.Clear, tracker.sync("ma'nong", allowed = false, nowMs = 320L))
        assertFalse(tracker.active)
    }

    @Test
    fun commitReplacesComposingSpanWithoutEmittingStaleClear() {
        val tracker = InlineComposingTracker()
        tracker.sync("ni'hao", allowed = true, nowMs = 500L)
        assertTrue(tracker.active)

        tracker.onCommitText(nowMs = 540L)
        assertFalse(tracker.active)
        assertEquals("", tracker.text)

        // Subsequent clearComposition sees inactive tracker and does not clear committed text.
        assertEquals(InlineComposingTracker.SyncAction.None, tracker.sync("", allowed = false, nowMs = 545L))

        // Partial commit continuation immediately starts a fresh span for the remaining tail.
        assertEquals(InlineComposingTracker.SyncAction.Set("shi'jie"), tracker.sync("shi'jie", allowed = true, nowMs = 550L))
    }

    @Test
    fun stripFromLeftContextRemovesOnlyActiveComposingSuffix() {
        val tracker = InlineComposingTracker()
        assertEquals("我在", tracker.stripFromLeftContext("我在"))

        tracker.sync("shang'ban", allowed = true, nowMs = 100L)
        assertEquals("我在", tracker.stripFromLeftContext("我在shang'ban"))
        // If editor text does not end with our composing text (e.g. host ignored composing), leave intact.
        assertEquals("我在开会", tracker.stripFromLeftContext("我在开会"))

        tracker.onCommitText(nowMs = 150L)
        assertEquals("我在上班", tracker.stripFromLeftContext("我在上班"))
    }

    @Test
    fun externalCursorTapAndSelectionAbortWhileOwnComposingCallbacksStayActive() {
        val tracker = InlineComposingTracker()
        tracker.sync("ni'hao", allowed = true, nowMs = 1000L)

        // Normal host callback with cursor at end of composing span: keep composing.
        assertFalse(
            tracker.shouldAbortOnSelectionUpdate(
                oldSelStart = 2,
                oldSelEnd = 2,
                newSelStart = 8,
                newSelEnd = 8,
                candidatesStart = 2,
                candidatesEnd = 8,
                nowMs = 1020L,
            ),
        )

        // Stale pre-composing callback from undo-commit deleteSurroundingText (cursor 2 -> 0,
        // candidatesStart=-1) inside grace window must NOT abort the freshly restored composing span.
        assertFalse(
            tracker.shouldAbortOnSelectionUpdate(
                oldSelStart = 2,
                oldSelEnd = 2,
                newSelStart = 0,
                newSelEnd = 0,
                candidatesStart = -1,
                candidatesEnd = -1,
                nowMs = 1040L,
            ),
        )

        // User dragged a text selection range: always abort even inside grace window.
        assertTrue(
            tracker.shouldAbortOnSelectionUpdate(
                oldSelStart = 8,
                oldSelEnd = 8,
                newSelStart = 2,
                newSelEnd = 6,
                candidatesStart = 2,
                candidatesEnd = 8,
                nowMs = 1030L,
            ),
        )

        // User tapped elsewhere in editor after grace window (composing region dropped): abort.
        assertTrue(
            tracker.shouldAbortOnSelectionUpdate(
                oldSelStart = 8,
                oldSelEnd = 8,
                newSelStart = 0,
                newSelEnd = 0,
                candidatesStart = -1,
                candidatesEnd = -1,
                nowMs = 1200L,
            ),
        )

        // Cursor jumped inside or before composing span: abort.
        assertTrue(
            tracker.shouldAbortOnSelectionUpdate(
                oldSelStart = 8,
                oldSelEnd = 8,
                newSelStart = 4,
                newSelEnd = 4,
                candidatesStart = 2,
                candidatesEnd = 8,
                nowMs = 1200L,
            ),
        )
    }
}
