package link.socie.ime.ui

import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNotNull
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Test

class SkinsAndLayoutsTest {

    private val defaultEnter = EnterSpec("发送", null, accent = true)

    @Test
    fun allFiveSkinsExposeLightAndDarkVariantsCleanly() {
        assertEquals(5, Skins.NAMES.size)
        assertEquals("软糖手绘", Skins.NAMES[Skins.PASTEL])

        for (skin in listOf(Skins.COSMIC, Skins.PLAIN, Skins.FROST, Skins.INK)) {
            for (dark in listOf(false, true)) {
                val t = Skins.of(skin, dark)
                assertEquals(dark, t.dark)
                assertNull("Classic skin $skin must not enable pastel palette", t.pastel)
                assertFalse(t.borderAllKeys)
                assertFalse(t.centeredTopHints)
            }
        }

        for (dark in listOf(false, true)) {
            val pastel = Skins.of(Skins.PASTEL, dark)
            assertEquals(dark, pastel.dark)
            assertNotNull(pastel.pastel)
            assertNotNull(pastel.keyBorder)
            assertTrue(pastel.borderAllKeys)
            assertTrue(pastel.centeredTopHints)
            assertNotNull(pastel.spacePillColor)
            assertNotNull(pastel.t9RailCardBg)
            assertNull("Pastel skin keeps white character keys crisp without full-key shadow", pastel.keyShadow)
            assertNotNull(pastel.cornerKeyShadow)
            assertNotNull(pastel.cornerBoostRadiusDp)
        }
    }

    @Test
    fun chinese26KeyLayoutHasAllLettersAndPastelRoles() {
        val layout = Layouts.chinese(defaultEnter, halfPunct = false)
        assertEquals(4, layout.rows.size)
        val keys = layout.rows.flatMap { it.keys }
        val letters = keys.mapNotNull { (it.action as? KeyAction.Letter)?.ch }.toSet()
        assertEquals(('a'..'z').toSet(), letters)

        val sep = keys.first { it.action == KeyAction.Separator }
        assertEquals(KeyTone.SKY, sep.tone)
        assertEquals(KeyCorner.TOP_LEFT, sep.corner)

        val bksp = keys.first { it.action == KeyAction.Backspace }
        assertEquals(KeyTone.APRICOT, bksp.tone)
        assertEquals(KeyCorner.TOP_RIGHT, bksp.corner)

        val sym = keys.first { it.action == KeyAction.ShowSymbols }
        assertEquals(KeyTone.APRICOT, sym.tone)
        assertEquals(KeyCorner.BOTTOM_LEFT, sym.corner)

        val enter = keys.first { it.action == KeyAction.Enter }
        assertEquals(KeyTone.CORAL, enter.tone)
        assertEquals(KeyCorner.BOTTOM_RIGHT, enter.corner)
    }

    @Test
    fun chineseT9LayoutSwitchesSidebarBetweenPunctuationAndSyllables() {
        val idle = Layouts.chineseT9(
            enter = defaultEnter,
            halfPunct = false,
            composing = false,
            sidebar = emptyList(),
            sidebarConsumed = emptyList(),
        )
        assertEquals(4, idle.rows.size)
        assertEquals(3, idle.scrollRows)
        assertFalse(idle.mainScrollable)
        assertTrue(idle.side.size >= 10)
        assertEquals("t9_punct", idle.scrollKey)
        val idleDigits = idle.rows.flatMap { it.keys }.mapNotNull { (it.action as? KeyAction.T9Digit)?.digit }.toSet()
        assertEquals(('2'..'9').toSet(), idleDigits)

        val composing = Layouts.chineseT9(
            enter = defaultEnter,
            halfPunct = false,
            composing = true,
            sidebar = listOf("ni", "mi", "ng"),
            sidebarConsumed = listOf(2, 2, 2),
        )
        assertNull(composing.scrollKey)
        assertEquals(3, composing.side.size)
        assertEquals(KeyKind.LIST_ON, composing.side[0].keys[0].kind)
        assertEquals(KeyAction.T9LockSyllable("ni", 2), composing.side[0].keys[0].action)
        val oneKey = composing.rows[0].keys[0]
        assertEquals("分词", oneKey.label)
        assertEquals("'", oneKey.caption)
        val clearKey = composing.rows[1].keys.last()
        assertEquals(KeyAction.ClearComposition, clearKey.action)
        assertEquals(KeyTone.SKY, clearKey.tone)
        // Outer corners: Row 3 Enter stays NORMAL while Row 4 bottom-right lang key carries BOTTOM_RIGHT.
        assertEquals(KeyCorner.NORMAL, idle.rows[2].keys.last().corner)
        assertEquals(KeyCorner.BOTTOM_RIGHT, idle.rows[3].keys.last().corner)
    }

    @Test
    fun passwordLayoutIncludesDedicatedDigitRowAndNoSymbolSwitch() {
        val pwd = Layouts.password(ShiftState.OFF, defaultEnter)
        assertEquals(5, pwd.rows.size)
        assertEquals(10, pwd.rows[0].keys.size)
        val actions = pwd.rows.flatMap { it.keys }.map { it.action }
        assertFalse(actions.any { it == KeyAction.ShowSymbols })
    }

    @Test
    fun actionForSymbolSplitsPairedBrackets() {
        assertEquals(KeyAction.Pair("（", "）"), Layouts.actionForSymbol("（）"))
        assertEquals(KeyAction.Pair("“", "”"), Layouts.actionForSymbol("“”"))
        assertEquals(KeyAction.Pair("(", ")"), Layouts.actionForSymbol("()"))
        assertEquals(KeyAction.Text("，"), Layouts.actionForSymbol("，"))
    }

    @Test
    fun editLayoutGroupsDpadClipboardAndCornersCleanly() {
        val idle = Layouts.edit(selecting = false, enter = defaultEnter)
        val keys = idle.rows.flatMap { it.keys }

        val bksp = keys.first { it.action == KeyAction.Backspace }
        assertEquals("Interior backspace in edit grid must not carry outer corner boost", KeyCorner.NORMAL, bksp.corner)
        assertEquals(KeyTone.APRICOT, bksp.tone)

        for (dir in listOf(EditOp.UP, EditOp.DOWN, EditOp.LEFT, EditOp.RIGHT)) {
            val k = keys.first { it.action == KeyAction.Edit(dir) }
            assertEquals("D-pad $dir should use crisp CHAR key face", KeyKind.CHAR, k.kind)
        }
        for (clip in listOf(EditOp.COPY, EditOp.CUT, EditOp.PASTE)) {
            val k = keys.first { it.action == KeyAction.Edit(clip) }
            assertEquals(KeyTone.SKY, k.tone)
        }
        val back = keys.first { it.action == KeyAction.ShowLetters }
        assertEquals(KeyTone.SAGE, back.tone)
        assertEquals(KeyCorner.BOTTOM_LEFT, back.corner)

        val enter = keys.first { it.action == KeyAction.Enter }
        assertEquals(KeyTone.CORAL, enter.tone)
        assertEquals(KeyCorner.BOTTOM_RIGHT, enter.corner)

        val selIdle = keys.first { it.action == KeyAction.Edit(EditOp.SELECT) }
        assertEquals(KeyTone.SKY, selIdle.tone)
        assertEquals(KeyKind.FN, selIdle.kind)

        val selActive = Layouts.edit(selecting = true, enter = defaultEnter)
            .rows.flatMap { it.keys }
            .first { it.action == KeyAction.Edit(EditOp.SELECT) }
        assertEquals(KeyTone.CORAL, selActive.tone)
        assertEquals(KeyKind.ACCENT, selActive.kind)
    }

    @Test
    fun numberPadHexPadAndSymbolPickerHaveConsistentRoles() {
        val npKeys = Layouts.numberPad(defaultEnter).rows.flatMap { it.keys }
        assertEquals(KeyCorner.NORMAL, npKeys.first { it.action == KeyAction.Backspace }.corner)
        assertEquals(KeyTone.APRICOT, npKeys.first { it.action == KeyAction.Backspace }.tone)
        assertEquals(KeyCorner.BOTTOM_RIGHT, npKeys.first { it.action == KeyAction.Enter }.corner)

        val hexKeys = Layouts.hexPad().rows.flatMap { it.keys }
        assertEquals(KeyCorner.NORMAL, hexKeys.first { it.action == KeyAction.Backspace }.corner)
        assertEquals(KeyCorner.BOTTOM_LEFT, hexKeys.first { it.action == KeyAction.HexClose }.corner)
        assertEquals(KeyCorner.BOTTOM_RIGHT, hexKeys.first { it.action == KeyAction.HexInsert }.corner)

        val picker = Layouts.symbolPicker(listOf("常用", "数学", "箭头"), current = 1, columns = 3)
        val catKeys = picker.rows.first().keys
        assertEquals(KeyKind.CHAR, catKeys[0].kind)
        assertEquals(KeyKind.ACCENT, catKeys[1].kind)
        assertEquals(KeyTone.CORAL, catKeys[1].tone)
        assertEquals(KeyKind.CHAR, catKeys[2].kind)
    }
}
