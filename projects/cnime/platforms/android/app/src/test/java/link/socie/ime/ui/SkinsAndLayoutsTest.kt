package link.socie.ime.ui

import link.socie.ime.AutoReplaceUndoBuffer
import link.socie.ime.ComposedUndoBuffer
import link.socie.ime.ComposedUndoSnapshot
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNotEquals
import org.junit.Assert.assertNotNull
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Test
import uniffi.ime_ffi.T9SidebarKind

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

        val composingEmpty = Layouts.chineseT9(
            enter = defaultEnter,
            halfPunct = false,
            composing = true,
            sidebar = emptyList(),
            sidebarConsumed = emptyList(),
        )
        // Composing with an empty sidebar must NEVER fall back to punctuation marks.
        assertTrue(composingEmpty.side.isEmpty())
        assertEquals("t9_sidebar", composingEmpty.scrollKey)
        assertTrue(composingEmpty.sideWidthDp > 0f)

        val composing = Layouts.chineseT9(
            enter = defaultEnter,
            halfPunct = false,
            composing = true,
            sidebar = listOf("qu", "pu", "sh", "q"),
            sidebarConsumed = listOf(2, 2, 2, 1),
            sidebarKinds = listOf(
                T9SidebarKind.FULL_SYLLABLE,
                T9SidebarKind.FULL_SYLLABLE,
                T9SidebarKind.DIGRAPH_INITIAL,
                T9SidebarKind.SINGLE_INITIAL,
            ),
        )
        assertEquals("t9_sidebar", composing.scrollKey)
        assertEquals(4, composing.side.size)
        // Item 0 must NOT use solid LIST_ON (would look falsely locked); uses subtle non-solid preview instead.
        assertNotEquals(KeyKind.LIST_ON, composing.side[0].keys[0].kind)
        assertEquals(KeyKind.LIST, composing.side[0].keys[0].kind)
        assertTrue(composing.side[0].keys[0].subtleHighlight)
        assertFalse(composing.side[0].keys[0].mutedLabel)
        assertFalse(composing.side[1].keys[0].subtleHighlight)
        assertFalse(composing.side[1].keys[0].mutedLabel)
        assertFalse(composing.side[1].keys[0].dividerBefore)
        // Initials are muted and separated from full syllables by a single lightweight divider.
        assertTrue(composing.side[2].keys[0].mutedLabel)
        assertTrue(composing.side[2].keys[0].dividerBefore)
        assertTrue(composing.side[3].keys[0].mutedLabel)
        assertFalse(composing.side[3].keys[0].dividerBefore)
        assertEquals(KeyAction.T9LockSyllable("qu", 2), composing.side[0].keys[0].action)
        val oneKey = composing.rows[0].keys[0]
        assertEquals("分词", oneKey.label)
        assertEquals("'", oneKey.caption)
        val clearKey = composing.rows[1].keys.last()
        assertEquals(KeyAction.ClearComposition, clearKey.action)
        assertEquals(KeyTone.SKY, clearKey.tone)
        // Outer corners: Row 2 Enter spans 2 rows and carries BOTTOM_RIGHT; Row 3 ToggleLang stays NORMAL.
        val idleEnter = idle.rows[2].keys.last()
        assertEquals(KeyAction.Enter, idleEnter.action)
        assertEquals(2, idleEnter.rowSpan)
        assertEquals(KeyCorner.BOTTOM_RIGHT, idleEnter.corner)
        val idleLang = idle.rows[3].keys.last()
        assertEquals(KeyAction.ToggleLang, idleLang.action)
        assertEquals(KeyCorner.NORMAL, idleLang.corner)
    }

    @Test
    fun chineseT9SchemeAContractKeysFlicksAndDeduplicatedSidebar() {
        val idleZh = Layouts.chineseT9(
            enter = defaultEnter,
            halfPunct = false,
            composing = false,
            sidebar = emptyList(),
            sidebarConsumed = emptyList(),
        )
        assertTrue(idleZh.columnGrid)
        assertEquals(54f, idleZh.sideWidthDp, 0.001f)
        assertEquals(8f, idleZh.sideMainGapDp, 0.001f)
        assertEquals(0.70f, idleZh.compactRowScale ?: -1f, 0.001f)
        assertEquals(listOf(1f, 1f, 1f, 0.82f), idleZh.mainColumnWeights)
        assertTrue(idleZh.rows.all { it.heightDp == 50f })
        assertEquals(16, idleZh.rows.sumOf { it.keys.size })

        // Independent bottom-row "0" key is removed; Space long-press carries ["0"].
        val bottomKeys = idleZh.rows[3].keys
        assertEquals(4, bottomKeys.size)
        assertFalse(bottomKeys.any { it.action == KeyAction.Text("0") })
        assertEquals(KeyAction.ShowSymbols, bottomKeys[0].action)
        assertEquals(KeyCorner.BOTTOM_LEFT, bottomKeys[0].corner)
        assertEquals(KeyAction.ShowNumbers, bottomKeys[1].action)
        assertEquals(KeyAction.Space, bottomKeys[2].action)
        assertEquals(listOf("0"), bottomKeys[2].longPress)
        assertEquals(KeyAction.ToggleLang, bottomKeys[3].action)
        assertEquals(KeyCorner.NORMAL, bottomKeys[3].corner)

        // Key 1 idle (full-width) + Key 2..9 flickUp.
        val oneZh = idleZh.rows[0].keys[0]
        assertEquals(KeyAction.T9One, oneZh.action)
        assertEquals("，", oneZh.label)
        assertEquals("1", oneZh.caption)
        assertEquals("1", oneZh.flickUp)
        assertEquals(listOf("1") + Layouts.ZH_COMMA_CHOICES, oneZh.longPress)
        for (d in '2'..'9') {
            val dk = idleZh.rows.flatMap { it.keys }.first { it.action == KeyAction.T9Digit(d) }
            assertEquals(d.toString(), dk.flickUp)
            assertEquals(d.toString(), dk.longPress.first())
        }

        // Right-middle key idle (full-width): "。" with ZH_PERIOD_CHOICES.
        val midZh = idleZh.rows[1].keys.last()
        assertEquals(KeyAction.Text("。"), midZh.action)
        assertEquals("。", midZh.label)
        assertEquals(KeyTone.SKY, midZh.tone)
        assertEquals(Layouts.ZH_PERIOD_CHOICES, midZh.longPress)

        // Left sidebar idle (full-width): deduplicated "，" / "。", top 4 are ？ ！ 、 ：, retains @ / .
        val zhSideLabels = idleZh.side.map { it.keys.single().label }
        assertEquals(listOf("？", "！", "、", "："), zhSideLabels.take(4))
        assertFalse(zhSideLabels.contains("，"))
        assertFalse(zhSideLabels.contains("。"))
        assertTrue(zhSideLabels.contains("@"))
        assertTrue(zhSideLabels.contains("/"))
        assertTrue(zhSideLabels.contains("."))

        // Idle half-width mode.
        val idleEn = Layouts.chineseT9(
            enter = defaultEnter,
            halfPunct = true,
            composing = false,
            sidebar = emptyList(),
            sidebarConsumed = emptyList(),
        )
        val oneEn = idleEn.rows[0].keys[0]
        assertEquals(",", oneEn.label)
        assertEquals("1", oneEn.caption)
        assertEquals("1", oneEn.flickUp)
        assertEquals(listOf("1") + Layouts.EN_COMMA_CHOICES, oneEn.longPress)
        val midEn = idleEn.rows[1].keys.last()
        assertEquals(KeyAction.Text("."), midEn.action)
        assertEquals(".", midEn.label)
        assertEquals(Layouts.T9_EN_PERIOD_CHOICES, midEn.longPress)
        assertTrue("26-key EN_PERIOD_CHOICES remains untouched", Layouts.EN_PERIOD_CHOICES.contains("…"))
        val enSideLabels = idleEn.side.map { it.keys.single().label }
        assertEquals(listOf("?", "!", ":", ";"), enSideLabels.take(4))
        assertFalse(enSideLabels.contains(","))
        assertFalse(enSideLabels.contains("."))
        assertTrue(enSideLabels.contains("@"))
        assertTrue(enSideLabels.contains("/"))

        // Composing mode: Key 1 long-press is ["1", "'"] and flickUp stays "1".
        val comp = Layouts.chineseT9(
            enter = EnterSpec("确定", null, accent = false),
            halfPunct = false,
            composing = true,
            sidebar = listOf("ni"),
            sidebarConsumed = listOf(2),
        )
        val oneComp = comp.rows[0].keys[0]
        assertEquals("分词", oneComp.label)
        assertEquals("'", oneComp.caption)
        assertEquals("1", oneComp.flickUp)
        assertEquals(listOf("1", "'"), oneComp.longPress)
        val midComp = comp.rows[1].keys.last()
        assertEquals(KeyAction.ClearComposition, midComp.action)
        assertEquals("重输", midComp.label)
        assertTrue(midComp.longPress.isEmpty())
    }

    @Test
    fun t9NumbersMatchesT9GridAndLeavesClassicNumbersUntouched() {
        val t9Num = Layouts.t9Numbers(defaultEnter)
        val t9Main = Layouts.chineseT9(defaultEnter, halfPunct = false, composing = false, emptyList(), emptyList())
        assertTrue(t9Num.columnGrid)
        assertEquals(t9Main.sideWidthDp, t9Num.sideWidthDp, 0.001f)
        assertEquals(t9Main.sideMainGapDp, t9Num.sideMainGapDp, 0.001f)
        assertEquals(t9Main.mainColumnWeights, t9Num.mainColumnWeights)
        assertEquals(t9Main.compactRowScale, t9Num.compactRowScale)
        assertEquals(t9Main.rows.map { it.heightDp }, t9Num.rows.map { it.heightDp })
        assertEquals("t9_num_syms", t9Num.scrollKey)
        assertFalse(t9Num.mainScrollable)

        val sideLabels = t9Num.side.map { it.keys.single().label }
        assertEquals(listOf("+", "-", "*", "/"), sideLabels.take(4))
        assertTrue(sideLabels.contains("("))
        assertTrue(sideLabels.contains(")"))
        assertEquals(KeyAction.Text("("), t9Num.side.first { it.keys.single().label == "(" }.keys.single().action)
        assertEquals(KeyAction.Text(")"), t9Num.side.first { it.keys.single().label == ")" }.keys.single().action)

        val allKeys = t9Num.rows.flatMap { it.keys }
        assertEquals(16, allKeys.size)
        assertFalse("t9Numbers must never expose destructive ClearComposition/clear-all", allKeys.any { it.action == KeyAction.ClearComposition })
        assertEquals(('0'..'9').map { it.toString() }.toSet(), allKeys.mapNotNull { (it.action as? KeyAction.Text)?.text }.filter { it.length == 1 && it[0].isDigit() }.toSet())

        val r0Bksp = t9Num.rows[0].keys.last()
        assertEquals(KeyAction.Backspace, r0Bksp.action)
        assertEquals(KeyCorner.TOP_RIGHT, r0Bksp.corner)

        val r1Space = t9Num.rows[1].keys.last()
        assertEquals(KeyAction.Space, r1Space.action)
        assertEquals(KeyIcon.SPACE, r1Space.icon)
        assertNull(r1Space.label)

        val r2Enter = t9Num.rows[2].keys.last()
        assertEquals(KeyAction.Enter, r2Enter.action)
        assertEquals(2, r2Enter.rowSpan)
        assertEquals(KeyCorner.BOTTOM_RIGHT, r2Enter.corner)

        val r3 = t9Num.rows[3].keys
        assertEquals(4, r3.size)
        assertEquals(KeyAction.ShowLetters, r3[0].action)
        assertEquals(KeyTone.SAGE, r3[0].tone)
        assertEquals(KeyCorner.BOTTOM_LEFT, r3[0].corner)
        assertEquals(KeyAction.ShowSymbols, r3[1].action)
        assertEquals(KeyTone.APRICOT, r3[1].tone)
        assertEquals("符号 in t9Numbers must stay NORMAL so pastel corner icon does not hide its label", KeyCorner.NORMAL, r3[1].corner)
        assertEquals(KeyAction.Text("0"), r3[2].action)
        assertEquals(KeyKind.CHAR, r3[2].kind)
        assertEquals(KeyAction.Text("."), r3[3].action)
        assertEquals(KeyKind.CHAR, r3[3].kind)
        assertEquals(listOf(".", ",", ":", "-", "/"), r3[3].longPress)

        // Classic 26-key numbers() and system numberPad() stay untouched.
        val classicNum = Layouts.numbers(defaultEnter)
        assertFalse(classicNum.columnGrid)
        assertEquals(10, classicNum.rows[0].keys.size)
        assertEquals(t9Num, Layouts.numbersForMode(defaultEnter, t9Active = true))
        assertEquals(classicNum, Layouts.numbersForMode(defaultEnter, t9Active = false))
        assertFalse(Layouts.numberPad(defaultEnter).columnGrid)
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

    @Test
    fun backspaceDispatchRoutesInitialTapToUndoEligibleAndRepeatToClear() {
        val autoBuf = AutoReplaceUndoBuffer()
        val composedBuf = ComposedUndoBuffer()
        var singleTapCalls = 0
        var repeatCalls = 0
        var restoredLiteral: String? = null
        var restoredPinyin: String? = null

        val listener = object : KeyboardView.Listener {
            override fun onKey(action: KeyAction) {
                if (action == KeyAction.Backspace) {
                    singleTapCalls++
                    val auto = autoBuf.consumeIfMatching("Hello. ", nowMs = 1_200L, isRepeat = false)
                    if (auto != null) {
                        restoredLiteral = auto.restoreLiteralText
                        return
                    }
                    val comp = composedBuf.consumeIfMatching(
                        textBeforeCursor = "去理发",
                        nowMs = 1_200L,
                        enabled = true,
                        isSensitiveInput = false,
                        isRepeat = false,
                    )
                    if (comp != null) {
                        restoredPinyin = comp.restoreT9PinyinDisplay
                    }
                }
            }

            override fun onBackspaceRepeat() {
                repeatCalls++
                autoBuf.clear()
                composedBuf.clear()
            }

            override fun onKeyText(text: String, from: KeyAction) = Unit
            override fun onCursorStep(step: Int) = Unit
            override fun onClearComposition() = Unit
            override fun hapticsEnabled(): Boolean = false
        }

        // Initial Backspace press (isRepeat = false) MUST hit onKey(Backspace) and reverse ". " -> " ".
        autoBuf.record(committedText = ". ", restoreLiteralText = " ", nowMs = 1_000L)
        KeyboardView.dispatchBackspaceEvent(listener, isRepeat = false)
        assertEquals(1, singleTapCalls)
        assertEquals(0, repeatCalls)
        assertEquals(" ", restoredLiteral)

        // Held Backspace repeat (isRepeat = true) MUST hit onBackspaceRepeat() and clear undo buffers.
        autoBuf.record(committedText = ". ", restoreLiteralText = " ", nowMs = 1_000L)
        composedBuf.record(
            ComposedUndoSnapshot(
                committedText = "去理发",
                restoreT9Digits = "785432",
                restoreT9PinyinDisplay = "qu'li'fa",
                recordedAtMs = 1_000L,
            ),
            enabled = true,
            isSensitiveInput = false,
        )
        KeyboardView.dispatchBackspaceEvent(listener, isRepeat = true)
        assertEquals(1, singleTapCalls)
        assertEquals(1, repeatCalls)
        assertFalse(autoBuf.hasPending)
        assertFalse(composedBuf.hasPending)
        assertNull(restoredPinyin)
    }
}
