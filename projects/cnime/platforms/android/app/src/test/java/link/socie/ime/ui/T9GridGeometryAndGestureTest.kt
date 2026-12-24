package link.socie.ime.ui

import link.socie.ime.AutoReplaceUndoBuffer
import link.socie.ime.CommitSymbolTransaction
import link.socie.ime.ComposedUndoBuffer
import link.socie.ime.ComposedUndoSnapshot
import link.socie.ime.KeyHeightPreset
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertTrue
import org.junit.Test

class T9GridGeometryAndGestureTest {

    private val defaultEnter = EnterSpec("发送", null, accent = true)
    private val composingEnter = EnterSpec("确定", null, accent = false)

    private fun rectsOverlap(a: ColumnGridGeometry.Cell, b: ColumnGridGeometry.Cell): Boolean {
        val eps = 0.01f
        return a.leftDp < b.rightDp - eps &&
            a.rightDp > b.leftDp + eps &&
            a.topDp < b.bottomDp - eps &&
            a.bottomDp > b.topDp + eps
    }

    @Test
    fun columnGridZeroOverlapAlignmentAndBoundsAcrossAllScreenMatrices() {
        val widths = listOf(320f, 360f, 412f, 800f, 915f)
        val presets = listOf(
            KeyHeightPreset.factorFor(KeyHeightPreset.COMPACT),
            KeyHeightPreset.factorFor(KeyHeightPreset.NORMAL),
            KeyHeightPreset.factorFor(KeyHeightPreset.COMFORTABLE),
        )
        val layouts = listOf(
            Layouts.chineseT9(defaultEnter, halfPunct = false, composing = false, emptyList(), emptyList()),
            Layouts.chineseT9(composingEnter, halfPunct = false, composing = true, listOf("zhuang", "shuang", "zh", "z"), listOf(6, 6, 2, 1)),
            Layouts.t9Numbers(defaultEnter),
        )

        for (layout in layouts) {
            for (width in widths) {
                for (compact in listOf(false, true)) {
                    for (scale in presets) {
                        val g = ColumnGridGeometry.compute(width, layout, compact, scale)
                        assertEquals("All 16 main keys must be placed", 16, g.mainCells.size)
                        assertTrue("Every main key must live in PANE_FIXED", g.mainCells.all { it.pane == ColumnGridGeometry.PANE_FIXED })
                        assertTrue("Every side key must live in PANE_SIDE", g.sideCells.all { it.pane == ColumnGridGeometry.PANE_SIDE })

                        // Total height helper matches computed result identically.
                        assertEquals(g.totalHeightDp, ColumnGridGeometry.totalHeightDp(layout, compact, scale), 0.001f)

                        // Zero overlap between any pair of main cells, and every cell inside board bounds.
                        for (i in g.mainCells.indices) {
                            val a = g.mainCells[i]
                            assertTrue(a.widthDp > 0f && a.heightDp > 0f)
                            assertTrue(a.leftDp >= ColumnGridGeometry.SIDE_MARGIN_DP - 0.01f)
                            assertTrue(a.rightDp <= width - ColumnGridGeometry.SIDE_MARGIN_DP + 0.01f)
                            assertTrue(a.topDp >= g.padVDp - 0.01f)
                            assertTrue(a.bottomDp <= g.totalHeightDp - g.padVDp + 0.01f)
                            for (j in i + 1 until g.mainCells.size) {
                                assertFalse(
                                    "Overlap between ${a.spec.action} and ${g.mainCells[j].spec.action} at ${width}dp compact=$compact scale=$scale",
                                    rectsOverlap(a, g.mainCells[j]),
                                )
                            }
                        }

                        // Spanning Enter covers Row 2 top through Row 3 bottom with zero dead zones in paneAt.
                        val enterCell = g.mainCells.single { it.spec.action == KeyAction.Enter }
                        assertEquals(2, enterCell.rowSpan)
                        assertEquals(g.rowTopDp[2], enterCell.topDp, 0.001f)
                        assertEquals(g.rowBottomDp[3], enterCell.bottomDp, 0.001f)
                        assertEquals(g.mainColLeftDp[3], enterCell.leftDp, 0.001f)
                        assertEquals(g.mainColRightDp[3], enterCell.rightDp, 0.001f)
                        assertEquals(ColumnGridGeometry.PANE_FIXED, g.paneAt(enterCell.centerXDp, enterCell.topDp + 2f, hasSide = true))
                        assertEquals(ColumnGridGeometry.PANE_FIXED, g.paneAt(enterCell.centerXDp, g.rowBottomDp[2] + g.rowGapDp / 2f, hasSide = true))
                        assertEquals(ColumnGridGeometry.PANE_FIXED, g.paneAt(enterCell.centerXDp, enterCell.bottomDp - 2f, hasSide = true))

                        // Bottom-left key (符号 or 返回) aligns exactly with SIDE column edges.
                        val bottomLeft = g.mainCells.first { it.rowIdx == 3 && it.colIdx == 0 }
                        assertEquals(g.sideLeftDp, bottomLeft.leftDp, 0.001f)
                        assertEquals(g.sideRightDp, bottomLeft.rightDp, 0.001f)
                        assertEquals(ColumnGridGeometry.PANE_FIXED, g.paneAt(bottomLeft.centerXDp, bottomLeft.centerYDp, hasSide = true))
                        assertEquals(ColumnGridGeometry.PANE_SIDE, g.paneAt(g.sideLeftDp + 5f, g.viewportTopDp + 5f, hasSide = true))

                        // SIDE scrollbar thumb keeps >= 3dp clearance from both SIDE and MAIN edges.
                        assertTrue(g.sideThumbLeftDp - g.sideRightDp >= 3.0f - 0.001f)
                        assertTrue(g.mainLeftDp - g.sideThumbRightDp >= 3.0f - 0.001f)

                        // SIDE row height obeys >= 26dp minimum even on compact landscape,
                        // starts at viewportTopDp, and has zero internal overlap.
                        if (g.sideCells.isNotEmpty()) {
                            assertEquals(g.viewportTopDp, g.sideCells.first().topDp, 0.001f)
                        }
                        for (idx in g.sideCells.indices) {
                            val sc = g.sideCells[idx]
                            assertTrue("SIDE row height ${sc.heightDp} < 26dp", sc.heightDp >= 26f - 0.001f)
                            assertEquals(g.sideLeftDp, sc.leftDp, 0.001f)
                            assertEquals(g.sideRightDp, sc.rightDp, 0.001f)
                            if (idx > 0) {
                                val prev = g.sideCells[idx - 1]
                                assertTrue("SIDE cells must not overlap vertically", sc.topDp >= prev.bottomDp - 0.001f)
                                assertFalse("SIDE cells pairwise overlap", rectsOverlap(prev, sc))
                            }
                        }

                        // PASTEL sidebar text room stays 44dp (54 - 2*2.5 - 5) so 6-letter `zhuang` fits cleanly.
                        assertEquals(44.0f, g.pastelSideTextRoomDp(), 0.001f)
                    }
                }
            }
        }
    }

    @Test
    fun pastelCornerBoostAndRailInnerClipRadiiStayValidOnNarrowCompactLandscape() {
        val pastel = Skins.of(Skins.PASTEL, dark = false)
        val boostDp = pastel.cornerBoostRadiusDp!!
        val borderDp = pastel.keyBorderWidthDp
        val layout = Layouts.chineseT9(defaultEnter, halfPunct = false, composing = false, emptyList(), emptyList())
        val g = ColumnGridGeometry.compute(
            widthDp = 320f,
            layout = layout,
            compact = true,
            heightScale = KeyHeightPreset.factorFor(KeyHeightPreset.COMPACT),
        )

        // All outer corner keys stay well-formed under KeyboardView's `min(boost, minDim * 0.56f)` clamp.
        val cornerCells = g.mainCells.filter { it.spec.corner != KeyCorner.NORMAL }
        assertEquals(3, cornerCells.size) // TOP_RIGHT (bksp), BOTTOM_LEFT (符号), BOTTOM_RIGHT (Enter)
        for (cell in cornerCells) {
            val minDim = minOf(cell.widthDp, cell.heightDp)
            assertTrue("Corner key ${cell.spec.action} minDim must stay >= 28dp", minDim >= 28f)
            val clampedBoost = minOf(boostDp, minDim * 0.56f)
            val clampedBase = minOf(pastel.radiusDp, minDim * 0.42f)
            assertTrue(clampedBoost > clampedBase)
            assertTrue(clampedBoost <= minDim * 0.56f + 0.001f)
        }

        // PASTEL rail card rounded clip path stays strictly positive inside the 1.5dp border.
        val railW = g.sideRightDp - g.sideLeftDp
        val railH = g.viewportBottomDp - g.viewportTopDp
        assertTrue(railW > 2f * borderDp && railH > 2f * borderDp)
        val railBoost = minOf(boostDp, railW * 0.42f)
        val innerBoost = maxOf(0f, railBoost - borderDp)
        val innerBase = maxOf(0f, pastel.radiusDp - borderDp)
        assertTrue("Inner TOP_LEFT rail clip radius must exceed base radius", innerBoost > innerBase)
        assertTrue(innerBase > 0f)
    }

    @Test
    fun chineseT9AndT9NumbersExactReferenceMetricsAndCenterAlignment() {
        val t9 = Layouts.chineseT9(defaultEnter, halfPunct = false, composing = false, emptyList(), emptyList())
        val t9Num = Layouts.t9Numbers(defaultEnter)

        // 360dp portrait standard: exact doc 176 §5.1 & §5.2 targets.
        val g360 = ColumnGridGeometry.compute(360f, t9, compact = false, heightScale = 1.0f)
        assertEquals(240.0f, g360.totalHeightDp, 0.01f)
        assertEquals(166.0f, g360.viewportBottomDp - g360.viewportTopDp, 0.01f)
        assertEquals(71.20f, g360.mainColRightDp[0] - g360.mainColLeftDp[0], 0.05f)
        assertEquals(58.39f, g360.mainColRightDp[3] - g360.mainColLeftDp[3], 0.05f)
        val enter360 = g360.mainCells.single { it.spec.action == KeyAction.Enter }
        assertEquals(108.0f, enter360.heightDp, 0.01f)
        val space360 = g360.mainCells.single { it.spec.action == KeyAction.Space }
        val col2Center360 = (g360.mainColLeftDp[1] + g360.mainColRightDp[1]) / 2f
        assertEquals("Spacebar centerX must match Col 2 centerX", col2Center360, space360.centerXDp, 0.001f)
        assertEquals(99.69f, space360.widthDp, 0.05f)
        val numKey360 = g360.mainCells.single { it.spec.action == KeyAction.ShowNumbers }
        val langKey360 = g360.mainCells.single { it.spec.action == KeyAction.ToggleLang }
        assertEquals(56.96f, numKey360.widthDp, 0.05f)
        assertEquals(numKey360.widthDp, langKey360.widthDp, 0.001f)

        // 412dp portrait standard.
        val g412 = ColumnGridGeometry.compute(412f, t9, compact = false, heightScale = 1.0f)
        assertEquals(84.82f, g412.mainColRightDp[0] - g412.mainColLeftDp[0], 0.05f)
        assertEquals(69.55f, g412.mainColRightDp[3] - g412.mainColLeftDp[3], 0.05f)
        val space412 = g412.mainCells.single { it.spec.action == KeyAction.Space }
        assertEquals((g412.mainColLeftDp[1] + g412.mainColRightDp[1]) / 2f, space412.centerXDp, 0.001f)
        assertEquals(118.74f, space412.widthDp, 0.05f)

        // Landscape standard (compactRowScale = 0.70f -> totalHeight = 170dp, Enter = 76dp, SIDE row >= 26dp).
        val gLand = ColumnGridGeometry.compute(800f, t9, compact = true, heightScale = 1.0f)
        assertEquals(0.70f, gLand.rowScale, 0.001f)
        assertEquals(170.0f, gLand.totalHeightDp, 0.01f)
        assertEquals(76.0f, gLand.mainCells.single { it.spec.action == KeyAction.Enter }.heightDp, 0.01f)
        assertEquals(26.0f, gLand.sideCells.first().heightDp, 0.01f)

        // t9Numbers: exact height parity + bottom row [符号 | 0 | .] aligns strictly with Col 1 / Col 2 / Col 3.
        val gn360 = ColumnGridGeometry.compute(360f, t9Num, compact = false, heightScale = 1.0f)
        assertEquals(g360.totalHeightDp, gn360.totalHeightDp, 0.001f)
        val symBottom = gn360.mainCells.single { it.spec.action == KeyAction.ShowSymbols }
        val zeroBottom = gn360.mainCells.single { it.spec.action == KeyAction.Text("0") }
        val dotBottom = gn360.mainCells.single { it.spec.action == KeyAction.Text(".") }
        assertEquals(gn360.mainColLeftDp[0], symBottom.leftDp, 0.001f)
        assertEquals(gn360.mainColRightDp[0], symBottom.rightDp, 0.001f)
        assertEquals(gn360.mainColLeftDp[1], zeroBottom.leftDp, 0.001f)
        assertEquals(gn360.mainColRightDp[1], zeroBottom.rightDp, 0.001f)
        assertEquals(gn360.mainColLeftDp[2], dotBottom.leftDp, 0.001f)
        assertEquals(gn360.mainColRightDp[2], dotBottom.rightDp, 0.001f)
    }

    @Test
    fun t9FlickGestureConeHysteresisAndNeighborSlideGuards() {
        val density = 3f
        val touchSlop = 8f * density // 24px -> 1.5x = 36px, portrait 18dp = 54px, landscape 14dp = 42px

        assertEquals(54f, T9FlickGesture.triggerThresholdPx(touchSlop, density, compact = false), 0.01f)
        assertEquals(42f, T9FlickGesture.triggerThresholdPx(touchSlop, density, compact = true), 0.01f)
        assertEquals(24f, T9FlickGesture.cancelThresholdPx(density, compact = false), 0.01f)
        assertEquals(18f, T9FlickGesture.cancelThresholdPx(density, compact = true), 0.01f)

        // Large touchSlop scales up the trigger threshold safely.
        assertEquals(75f, T9FlickGesture.triggerThresholdPx(50f, density, compact = false), 0.01f)

        // Micro-jitter (-4dp) neither enters upward cone nor triggers flick.
        assertFalse(T9FlickGesture.inUpwardCone(0f, -4f * density, touchSlop))
        assertFalse(T9FlickGesture.shouldTriggerFlick(0f, -4f * density, touchSlop, density, compact = false))

        // Mid-stroke (-12dp straight up) enters upward cone to suspend neighbour slide, without triggering yet.
        assertTrue(T9FlickGesture.inUpwardCone(0f, -12f * density, touchSlop))
        assertFalse(T9FlickGesture.shouldTriggerFlick(0f, -12f * density, touchSlop, density, compact = false))

        // Portrait triggers at -18dp; landscape triggers at -14dp.
        assertTrue(T9FlickGesture.shouldTriggerFlick(0f, -18f * density, touchSlop, density, compact = false))
        assertFalse(T9FlickGesture.shouldTriggerFlick(0f, -14f * density, touchSlop, density, compact = false))
        assertTrue(T9FlickGesture.shouldTriggerFlick(0f, -14f * density, touchSlop, density, compact = true))

        // Directional ±35° cone (tan = 0.70): symmetric +dx/-dx acceptance and exact boundary check.
        val dy20 = -20f * density
        val maxConeDx = 20f * density * T9FlickGesture.CONE_TAN // exact tan(35°) boundary
        assertTrue(T9FlickGesture.shouldTriggerFlick(10f * density, dy20, touchSlop, density, compact = false))
        assertTrue(T9FlickGesture.shouldTriggerFlick(-10f * density, dy20, touchSlop, density, compact = false))
        assertTrue(T9FlickGesture.shouldTriggerFlick(maxConeDx, dy20, touchSlop, density, compact = false))
        assertTrue(T9FlickGesture.shouldTriggerFlick(-maxConeDx, dy20, touchSlop, density, compact = false))
        assertFalse(T9FlickGesture.shouldTriggerFlick(maxConeDx + 0.5f, dy20, touchSlop, density, compact = false))
        assertFalse(T9FlickGesture.shouldTriggerFlick(-(maxConeDx + 0.5f), dy20, touchSlop, density, compact = false))
        assertFalse(T9FlickGesture.shouldTriggerFlick(20f * density, dy20, touchSlop, density, compact = false))
        assertFalse(T9FlickGesture.shouldTriggerFlick(-20f * density, dy20, touchSlop, density, compact = false))

        val dy12 = -12f * density
        val maxMidDx = 12f * density * T9FlickGesture.CONE_TAN
        assertTrue(T9FlickGesture.inUpwardCone(-maxMidDx, dy12, touchSlop))
        assertTrue(T9FlickGesture.inUpwardCone(maxMidDx, dy12, touchSlop))
        assertFalse(T9FlickGesture.inUpwardCone(-(maxMidDx + 0.5f), dy12, touchSlop))
        assertFalse(T9FlickGesture.inUpwardCone(15f * density, dy12, touchSlop))

        // Hysteresis band: -12dp (portrait) / -10dp (landscape) stays latched; -7dp / -5dp cancels back to PRESS.
        assertFalse(T9FlickGesture.shouldCancelFlick(-12f * density, density, compact = false))
        assertTrue(T9FlickGesture.shouldCancelFlick(-7f * density, density, compact = false))
        assertFalse(T9FlickGesture.shouldCancelFlick(-10f * density, density, compact = true))
        assertTrue(T9FlickGesture.shouldCancelFlick(-5f * density, density, compact = true))

        // Neighbor-slide safety guards: Enter and ClearComposition are protected from misfire.
        assertFalse(T9FlickGesture.canSlideFrom(KeyAction.Enter, KeyKind.ACCENT))
        assertFalse(T9FlickGesture.canSlideInto(KeyAction.Enter, KeyKind.ACCENT))
        assertFalse(T9FlickGesture.canSlideInto(KeyAction.ClearComposition, KeyKind.FN))
        assertFalse(T9FlickGesture.canSlideFrom(KeyAction.Space, KeyKind.SPACE))
        assertFalse(T9FlickGesture.canSlideInto(KeyAction.Space, KeyKind.FN))
        assertFalse(T9FlickGesture.canSlideFrom(KeyAction.Backspace, KeyKind.FN))
        assertFalse(T9FlickGesture.canSlideInto(KeyAction.Backspace, KeyKind.FN))
        assertTrue(T9FlickGesture.canSlideFrom(KeyAction.T9Digit('5'), KeyKind.CHAR))
        assertTrue(T9FlickGesture.canSlideInto(KeyAction.T9Digit('6'), KeyKind.CHAR))
        assertTrue(T9FlickGesture.canSlideInto(KeyAction.T9One, KeyKind.CHAR))
    }

    @Test
    fun pressPreviewTextShowsLettersForT9DigitsAndSemanticLabelForKeyOne() {
        val idleZh = Layouts.chineseT9(defaultEnter, halfPunct = false, composing = false, emptyList(), emptyList())
        val idleEn = Layouts.chineseT9(defaultEnter, halfPunct = true, composing = false, emptyList(), emptyList())
        val comp = Layouts.chineseT9(composingEnter, halfPunct = false, composing = true, listOf("ni"), listOf(2))

        val key2 = idleZh.rows[0].keys[1]
        val key9 = idleZh.rows[2].keys[2]
        assertEquals("ABC", pressPreviewText(key2))
        assertEquals("WXYZ", pressPreviewText(key9))
        assertEquals("，", pressPreviewText(idleZh.rows[0].keys[0]))
        assertEquals(",", pressPreviewText(idleEn.rows[0].keys[0]))
        assertEquals("分词", pressPreviewText(comp.rows[0].keys[0]))

        val letterA = Layouts.chinese(defaultEnter).rows[1].keys[0]
        assertEquals("a", pressPreviewText(letterA))
    }

    @Test
    fun composingKeyOneLongPressApostropheRoutesToSeparatorWhileDigitCommits() {
        // Composing T9 Key 1 -> picking "'" from longPress = ["1", "'"] routes to syllable separator.
        assertTrue(shouldRouteKeyTextToT9Separator("'", KeyAction.T9One, isT9Active = true, hasComposition = true))
        // Picking "1" (flick-up or long-press) commits top-1 + "1" via commitSymbol.
        assertFalse(shouldRouteKeyTextToT9Separator("1", KeyAction.T9One, isT9Active = true, hasComposition = true))
        // Idle T9 Key 1 -> "'" commits literal apostrophe, not separator.
        assertFalse(shouldRouteKeyTextToT9Separator("'", KeyAction.T9One, isT9Active = true, hasComposition = false))
        // Non-T9 mode or other T9 digit keys never route to T9One separator.
        assertFalse(shouldRouteKeyTextToT9Separator("'", KeyAction.T9One, isT9Active = false, hasComposition = true))
        assertFalse(shouldRouteKeyTextToT9Separator("'", KeyAction.T9Digit('2'), isT9Active = true, hasComposition = true))
    }

    @Test
    fun commitSymbolTransactionBatchesComposingFlickAndClearsUndoAndPredictions() {
        val events = ArrayList<String>()
        val autoBuf = AutoReplaceUndoBuffer()
        val composedBuf = ComposedUndoBuffer()
        var predictionCleared = false

        // Simulate composing "第" in normal mode, then flicking up Key 1 ("1").
        autoBuf.record(". ", " ", nowMs = 1_000L)
        composedBuf.record(
            ComposedUndoSnapshot(committedText = "旧词", restoreComposing26 = "jiuci", recordedAtMs = 1_000L),
            enabled = true,
            isSensitiveInput = false,
        )

        val ran = CommitSymbolTransaction.execute(
            text = "1",
            hasComposition = true,
            beginBatchEdit = { events += "beginBatch" },
            endBatchEdit = { events += "endBatch" },
            commitComposition = {
                events += "commitComp:第"
                // Simulate applyPick transiently recording undo for "第" before symbol clears it.
                composedBuf.record(
                    ComposedUndoSnapshot(committedText = "第", restoreT9Digits = "34", recordedAtMs = 1_100L),
                    enabled = true,
                    isSensitiveInput = false,
                )
            },
            clearAllUndoBuffers = {
                events += "clearUndo"
                autoBuf.clear()
                composedBuf.clear()
            },
            resetEnglishSpace = { events += "resetSpace" },
            clearPredictionChain = {
                events += "clearPred"
                predictionCleared = true
            },
            commitSymbolText = { s -> events += "commitSym:$s" },
        )

        assertTrue(ran)
        assertEquals(
            listOf("beginBatch", "commitComp:第", "clearUndo", "resetSpace", "clearPred", "commitSym:1", "endBatch"),
            events,
        )
        assertFalse("Undo buffers must be cleared so subsequent Backspace deletes only '1'", composedBuf.hasPending)
        assertFalse(autoBuf.hasPending)
        assertTrue(predictionCleared)

        // Exception safety: endBatchEdit must still execute even if commit throws.
        var endedOnFailure = false
        val threw = runCatching {
            CommitSymbolTransaction.execute(
                text = "1",
                hasComposition = true,
                beginBatchEdit = {},
                endBatchEdit = { endedOnFailure = true },
                commitComposition = { throw IllegalStateException("simulated IC failure") },
                clearAllUndoBuffers = {},
                resetEnglishSpace = {},
                clearPredictionChain = {},
                commitSymbolText = {},
            )
        }.isFailure
        assertTrue(threw)
        assertTrue("endBatchEdit must run in finally when batch fails", endedOnFailure)

        // SAFE-001 sensitive-field composing flick: batch edit wraps atomically and leaves zero undo snapshot.
        events.clear()
        val sensitiveComposingRan = CommitSymbolTransaction.execute(
            text = "5",
            hasComposition = true,
            beginBatchEdit = { events += "beginBatch" },
            endBatchEdit = { events += "endBatch" },
            commitComposition = {
                events += "commitComp:密"
                composedBuf.record(
                    ComposedUndoSnapshot(committedText = "密", restoreT9Digits = "64", recordedAtMs = 1_200L),
                    enabled = true,
                    isSensitiveInput = true,
                )
            },
            clearAllUndoBuffers = {
                events += "clearUndo"
                autoBuf.clear()
                composedBuf.clear()
            },
            resetEnglishSpace = { events += "resetSpace" },
            clearPredictionChain = { events += "clearPred" },
            commitSymbolText = { s -> events += "commitSym:$s" },
        )
        assertTrue(sensitiveComposingRan)
        assertEquals(
            listOf("beginBatch", "commitComp:密", "clearUndo", "resetSpace", "clearPred", "commitSym:5", "endBatch"),
            events,
        )
        assertFalse("SAFE-001 sensitive composing commit must leave zero ComposedUndoBuffer snapshot", composedBuf.hasPending)
        assertFalse(autoBuf.hasPending)

        // Idle mode: no batch edit overhead, still clears undo & predictions cleanly.
        events.clear()
        val idleRan = CommitSymbolTransaction.execute(
            text = "0",
            hasComposition = false,
            beginBatchEdit = { events += "beginBatch" },
            endBatchEdit = { events += "endBatch" },
            commitComposition = { events += "commitComp" },
            clearAllUndoBuffers = {
                events += "clearUndo"
                autoBuf.clear()
                composedBuf.clear()
            },
            resetEnglishSpace = { events += "resetSpace" },
            clearPredictionChain = { events += "clearPred" },
            commitSymbolText = { s -> events += "commitSym:$s" },
        )
        assertTrue(idleRan)
        assertEquals(listOf("clearUndo", "resetSpace", "clearPred", "commitSym:0"), events)
        assertFalse(composedBuf.hasPending)

        // Empty text is a clean no-op.
        assertFalse(
            CommitSymbolTransaction.execute(
                text = "",
                hasComposition = true,
                beginBatchEdit = { error("must not run") },
                endBatchEdit = { error("must not run") },
                commitComposition = { error("must not run") },
                clearAllUndoBuffers = { error("must not run") },
                resetEnglishSpace = { error("must not run") },
                clearPredictionChain = { error("must not run") },
                commitSymbolText = { error("must not run") },
            ),
        )
    }
}
