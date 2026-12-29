package link.socie.ime.ui

import link.socie.ime.KeyHeightPreset
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertTrue
import org.junit.Test
import uniffi.ime_ffi.T9SidebarKind

class T9ExpandedAndReadabilityTest {

    private val composingEnter = EnterSpec("确定", null, accent = false)

    @Test
    fun expandedT9PartitionerSplitsSentencesSoftFoldPrefixesSingleCharsAndPreservesSourceIndex() {
        val inputs = listOf(
            ExpandedT9CandidateInput(
                candidate = TopBar.Candidate("基础此举", fromPc = false, isLowConfidence = false, sourceIndex = 0),
                consumed = 0,
                pinyin = "ji chu ci ju",
                extra = false,
            ),
            ExpandedT9CandidateInput(
                candidate = TopBar.Candidate("基础比率", fromPc = true, isLowConfidence = false, sourceIndex = 1),
                consumed = 0,
                pinyin = "ji chu bi lv",
                extra = false,
            ),
            ExpandedT9CandidateInput(
                candidate = TopBar.Candidate("基础", fromPc = false, isLowConfidence = false, sourceIndex = 2),
                consumed = 5,
                pinyin = "ji chu",
                extra = false,
            ),
            ExpandedT9CandidateInput(
                candidate = TopBar.Candidate("几次", fromPc = false, isLowConfidence = false, sourceIndex = 3),
                consumed = 4,
                pinyin = "ji ci",
                extra = false,
            ),
            ExpandedT9CandidateInput(
                candidate = TopBar.Candidate("基础秘鲁", fromPc = true, isLowConfidence = true, sourceIndex = 4),
                consumed = 0,
                pinyin = "ji chu mi lu",
                extra = false,
            ),
            ExpandedT9CandidateInput(
                candidate = TopBar.Candidate("机", fromPc = false, isLowConfidence = false, sourceIndex = 5),
                consumed = 2,
                pinyin = "ji",
                extra = false,
            ),
            ExpandedT9CandidateInput(
                candidate = TopBar.Candidate("力", fromPc = false, isLowConfidence = false, sourceIndex = 6),
                consumed = 2,
                pinyin = "li",
                extra = false,
            ),
            ExpandedT9CandidateInput(
                candidate = TopBar.Candidate("加", fromPc = false, isLowConfidence = false, sourceIndex = 7),
                consumed = 3,
                pinyin = "jia",
                extra = false,
            ),
        )

        val parts = ExpandedT9Partitioner.partition(inputs)
        assertEquals(listOf("基础此举", "基础比率"), parts.primarySentences.map { it.candidate.text })
        assertEquals(listOf("基础秘鲁"), parts.foldedSentences.map { it.candidate.text })
        assertEquals(listOf("基础", "几次"), parts.multiCharPrefixes.map { it.candidate.text })
        assertEquals(listOf("机", "力", "加"), parts.singleChars.map { it.candidate.text })
        assertEquals(listOf("ji", "li", "jia"), parts.singleCharPinyins)

        // SA-185-08: authoritative sourceIndex MUST map every partitioned item back to full candidates list.
        assertEquals(0, resolveCandidateSourceIndex(parts.primarySentences[0].candidate, visualIndex = 0))
        assertEquals(1, resolveCandidateSourceIndex(parts.primarySentences[1].candidate, visualIndex = 1))
        assertEquals(4, resolveCandidateSourceIndex(parts.foldedSentences[0].candidate, visualIndex = 0))
        assertEquals(2, resolveCandidateSourceIndex(parts.multiCharPrefixes[0].candidate, visualIndex = 0))
        assertEquals(3, resolveCandidateSourceIndex(parts.multiCharPrefixes[1].candidate, visualIndex = 1))

        // Filtering single-char tab by reading preserves authoritative sourceIndex!
        val onlyLi = ExpandedT9Partitioner.filterSingleCharsByPinyin(parts.singleChars, "li")
        assertEquals(1, onlyLi.size)
        assertEquals("力", onlyLi[0].candidate.text)
        assertEquals(6, resolveCandidateSourceIndex(onlyLi[0].candidate, visualIndex = 0))

        // Fallback when sourceIndex == -1 uses visualIndex.
        val legacyCand = TopBar.Candidate("旧候选", fromPc = false)
        assertEquals(3, resolveCandidateSourceIndex(legacyCand, visualIndex = 3))

        // Safety: if all sentences were marked low-confidence, primarySentences must never become empty.
        val allFolded = listOf(
            ExpandedT9CandidateInput(
                candidate = TopBar.Candidate("兜底句", fromPc = false, isLowConfidence = true, sourceIndex = 0),
                consumed = 0,
                pinyin = "dou di ju",
                extra = false,
            ),
        )
        val safeParts = ExpandedT9Partitioner.partition(allFolded)
        assertEquals(1, safeParts.primarySentences.size)
        assertTrue(safeParts.foldedSentences.isEmpty())
    }

    @Test
    fun collapsedT9SlotRailSwitchesTemporarilyAndIncludesResetToSlot0() {
        // Default composing layout (slotRail == null) keeps slot 0 prefix rail untouched.
        val defaultRail = Layouts.chineseT9(
            enter = composingEnter,
            halfPunct = false,
            composing = true,
            sidebar = listOf("ji", "li", "j"),
            sidebarConsumed = listOf(2, 2, 1),
            sidebarKinds = listOf(
                T9SidebarKind.FULL_SYLLABLE,
                T9SidebarKind.FULL_SYLLABLE,
                T9SidebarKind.SINGLE_INITIAL,
            ),
            slotRail = null,
        )
        assertEquals("t9_sidebar", defaultRail.scrollKey)
        assertEquals(KeyAction.T9LockSyllable("ji", 2), defaultRail.side[0].keys.single().action)

        // Temporary slot disambiguation rail for slot 4 [7, 9) with active constraint "ku"
        val slotRail = Layouts.T9CollapsedSlotRail(
            startDigit = 7,
            endDigit = 9,
            slotOrdinal = 4,
            options = listOf(
                Layouts.T9CollapsedSlotOption(7, 9, "ju", isCrossBoundary = false),
                Layouts.T9CollapsedSlotOption(7, 9, "ku", isCrossBoundary = false),
                Layouts.T9CollapsedSlotOption(7, 9, "lu", isCrossBoundary = false),
                Layouts.T9CollapsedSlotOption(7, 10, "kun", isCrossBoundary = true),
            ),
            activeSyllable = "ku",
            leadSyllable = "ku",
        )
        val switched = Layouts.chineseT9(
            enter = composingEnter,
            halfPunct = false,
            composing = true,
            sidebar = listOf("ji", "li"),
            sidebarConsumed = listOf(2, 2),
            slotRail = slotRail,
        )
        assertEquals("t9_slot_rail_7_9", switched.scrollKey)
        val sideSpecs = switched.side.map { it.keys.single() }
        // Row 0: non-touchable "第4音" header
        assertEquals(KeyKind.HEADER, sideSpecs[0].kind)
        assertEquals("第4音", sideSpecs[0].label)
        // Row 1: "全部" clear-constraint chip when activeSyllable != null
        assertEquals("全部", sideSpecs[1].label)
        assertEquals(KeyAction.T9ClearSlotConstraint(7, 9), sideSpecs[1].action)
        // Sibling "ju" stays selectable (SA-185-03) and active "ku" shows LIST_ON
        val juSpec = sideSpecs.first { it.label == "ju" }
        assertEquals(KeyKind.LIST, juSpec.kind)
        assertEquals(KeyAction.T9ConstrainSlot(7, 9, "ju"), juSpec.action)
        val kuSpec = sideSpecs.first { it.label == "ku" }
        assertEquals(KeyKind.LIST_ON, kuSpec.kind)
        assertEquals(KeyAction.T9ClearSlotConstraint(7, 9), kuSpec.action)
        // Cross-boundary "kun" appears after a divider and is muted
        val kunSpec = sideSpecs.first { it.label == "kun" }
        assertTrue(kunSpec.dividerBefore)
        assertTrue(kunSpec.mutedLabel)
        // Final row is always "↩首音" returning to default slot 0 rail
        assertEquals("↩首音", sideSpecs.last().label)
        assertEquals(KeyAction.T9ResetRailToSlot0, sideSpecs.last().action)
    }

    @Test
    fun readableTextMetricsEnforces9pxAnd9dpFloorAcrossAllDensitiesAndCompactLandscape() {
        val densities = listOf(0.75f, 1.0f, 1.5f, 2.0f, 3.0f, 4.0f)
        val t9 = Layouts.chineseT9(composingEnter, halfPunct = false, composing = true, listOf("zhuang"), listOf(6))
        // Worst-case smallest key height: 320dp narrow screen, compact landscape, COMPACT height preset (0.88x).
        val worstGeom = ColumnGridGeometry.compute(
            widthDp = 320f,
            layout = t9,
            compact = true,
            heightScale = KeyHeightPreset.factorFor(KeyHeightPreset.COMPACT),
        )
        val minKeyHeightDp = worstGeom.mainCells.minOf { it.heightDp }
        assertTrue("Expected compact landscape key height ~30.8dp", minKeyHeightDp in 28f..32f)

        for (density in densities) {
            val minFloor = ReadableTextMetrics.minReadableTextPx(density)
            assertTrue("Floor must be >= 9px at density=$density", minFloor >= 9f)
            assertTrue("Floor must be >= 9dp at density=$density", minFloor >= 9f * density - 0.001f)

            val keyHeightPx = minKeyHeightDp * density
            // Previously `r.height() * 0.24f` dropped to 7.39dp (< 9px at 1.0x); now strictly clamped!
            val t9TopPx = ReadableTextMetrics.t9CenteredTopTextPx(keyHeightPx, density)
            assertTrue("t9CenteredTopTextPx=$t9TopPx below floor=$minFloor at density=$density", t9TopPx >= minFloor)

            val hintAsciiPx = ReadableTextMetrics.topHintTextPx(isFullWidthHint = false, keyHeightPx = keyHeightPx, density = density)
            assertTrue("topHintTextPx(ascii)=$hintAsciiPx below floor=$minFloor", hintAsciiPx >= minFloor)

            val hintFullPx = ReadableTextMetrics.topHintTextPx(isFullWidthHint = true, keyHeightPx = keyHeightPx, density = density)
            assertTrue("topHintTextPx(full)=$hintFullPx below floor=$minFloor", hintFullPx >= minFloor)

            val classicCapPx = ReadableTextMetrics.classicCaptionTextPx(captionDp = 10.5f, keyHeightPx = keyHeightPx, density = density)
            assertTrue("classicCaptionTextPx=$classicCapPx below floor=$minFloor", classicCapPx >= minFloor)

            // Narrow sidebar text scaled down by width ratio must still clamp >= floor.
            val clampedSmall = ReadableTextMetrics.clampTextPx(6.5f * density, density)
            assertTrue("clampTextPx=$clampedSmall below floor=$minFloor", clampedSmall >= minFloor)

            // TopBar PC superscript `⁺` across 14dp..18dp candidate font sizes never drops below 9px or 9dp.
            for (candDp in listOf(14f, 16f, 18f)) {
                val tagPx = ReadableTextMetrics.pcTagTextPx(candDp * density, density)
                assertTrue(
                    "pcTagTextPx=$tagPx below 9px/9dp floor=$minFloor for candDp=$candDp density=$density",
                    tagPx >= 9 && tagPx.toFloat() >= minFloor - 0.001f,
                )
            }
        }
        // Verify compact landscape pill strip width cap leaves ample room for candScroll & PC badge (P1 #4).
        assertTrue(
            "Compact landscape T9 pill strip fraction must stay <= 0.40f so candidates are never squeezed to 0px",
            TopBar.COMPACT_T9_PILL_MAX_WIDTH_FRACTION in 0.25f..0.40f,
        )
    }
}
