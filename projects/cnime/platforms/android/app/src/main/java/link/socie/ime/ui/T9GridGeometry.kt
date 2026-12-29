package link.socie.ime.ui

import kotlin.math.abs
import kotlin.math.ceil
import kotlin.math.max
import kotlin.math.min

/**
 * Pure-Kotlin minimum readable text size enforcer (`>= 9dp` AND `>= 9px` actual screen pixels)
 * shared across [KeyboardView], [TopBar], and [CandidatePanel] so every viewport density and
 * landscape compact preset respects the 9px readability floor.
 */
object ReadableTextMetrics {
    const val MIN_READABLE_DP = 9f
    const val MIN_READABLE_PX = 9f

    fun minReadableTextPx(density: Float): Float =
        max(MIN_READABLE_DP * density, MIN_READABLE_PX)

    fun clampTextPx(rawPx: Float, density: Float): Float =
        max(rawPx, minReadableTextPx(density))

    /** Exact pixel size for superscript `⁺` PC markers (never shrinks below `max(9dp, 9px)`). */
    fun pcTagTextPx(baseTextSizePx: Float, density: Float): Int =
        max((baseTextSizePx * 0.62f).toInt(), ceil(minReadableTextPx(density)).toInt())

    /** Clamped top-hint text size inside [KeyboardView.drawTopHintAndLabel]. */
    fun topHintTextPx(isFullWidthHint: Boolean, keyHeightPx: Float, density: Float): Float =
        clampTextPx(min((if (isFullWidthHint) 11f else 9.5f) * density, keyHeightPx * 0.24f), density)

    /** Clamped top caption size inside [KeyboardView.drawCaptionedLabel] (centered-top-hints skin). */
    fun t9CenteredTopTextPx(keyHeightPx: Float, density: Float): Float =
        clampTextPx(min(10f * density, keyHeightPx * 0.24f), density)

    /** Clamped bottom caption size inside [KeyboardView.drawCaptionedLabel] (classic skins). */
    fun classicCaptionTextPx(captionDp: Float, keyHeightPx: Float, density: Float): Float =
        clampTextPx(min(captionDp * density, keyHeightPx * 0.25f), density)
}

/**
 * Authoritative candidate index resolver (`SA-185-08`): partitioned views (collapsed strip hiding
 * low-confidence items, expanded grid, soft-fold drawer, prefix bar, single-char tab) must always
 * route picks and long-press menus back to [TopBar.Candidate.sourceIndex] when provided.
 */
fun resolveCandidateSourceIndex(candidate: TopBar.Candidate, visualIndex: Int): Int =
    if (candidate.sourceIndex >= 0) candidate.sourceIndex else visualIndex

/**
 * Pure-Kotlin candidate input and partitioning engine for the expanded T9 3-pane panel.
 */
data class ExpandedT9CandidateInput(
    val candidate: TopBar.Candidate,
    val consumed: Int,
    val pinyin: String,
    val extra: Boolean,
    val ruby: String? = null,
)

data class ExpandedT9Partitions(
    val primarySentences: List<ExpandedT9CandidateInput>,
    val foldedSentences: List<ExpandedT9CandidateInput>,
    val multiCharPrefixes: List<ExpandedT9CandidateInput>,
    val singleChars: List<ExpandedT9CandidateInput>,
    val singleCharPinyins: List<String>,
)

object ExpandedT9Partitioner {
    fun partition(all: List<ExpandedT9CandidateInput>): ExpandedT9Partitions {
        val primary = ArrayList<ExpandedT9CandidateInput>()
        val folded = ArrayList<ExpandedT9CandidateInput>()
        val prefixes = ArrayList<ExpandedT9CandidateInput>()
        val singles = ArrayList<ExpandedT9CandidateInput>()
        val singlePinyins = LinkedHashSet<String>()

        for (item in all) {
            if (item.consumed == 0) {
                if (item.candidate.isLowConfidence) {
                    folded += item
                } else {
                    primary += item
                }
            } else {
                val cpCount = item.candidate.text.codePointCount(0, item.candidate.text.length)
                if (cpCount == 1) {
                    singles += item
                    val firstSyl = item.pinyin.trim().substringBefore(' ').substringBefore('\'').lowercase()
                    if (firstSyl.isNotEmpty()) singlePinyins += firstSyl
                } else if (cpCount >= 2) {
                    prefixes += item
                }
            }
        }
        // Never leave the main grid blank if every sentence happened to carry isLowConfidence.
        if (primary.isEmpty() && folded.isNotEmpty()) {
            primary.addAll(folded)
            folded.clear()
        }
        return ExpandedT9Partitions(
            primarySentences = primary,
            foldedSentences = folded,
            multiCharPrefixes = prefixes,
            singleChars = singles,
            singleCharPinyins = singlePinyins.toList(),
        )
    }

    fun filterSingleCharsByPinyin(
        singleChars: List<ExpandedT9CandidateInput>,
        selectedPinyin: String?,
    ): List<ExpandedT9CandidateInput> {
        if (selectedPinyin.isNullOrBlank()) return singleChars
        val target = selectedPinyin.trim().lowercase()
        return singleChars.filter { item ->
            val firstSyl = item.pinyin.trim().substringBefore(' ').substringBefore('\'').lowercase()
            firstSyl == target
        }
    }
}

/**
 * Pure-Kotlin preview-bubble text selector for key press feedback:
 * - T9 digit keys (`2`..`9`) preview their letter group (`"ABC"`..`"WXYZ"`) rather than the digit.
 * - T9 `Key 1` previews its current semantic label (`"分词"` while composing, `"，"` or `","` idle).
 * - All other keys preview [KeySpec.label].
 */
internal fun pressPreviewText(spec: KeySpec): String? = when {
    spec.action is KeyAction.T9Digit && spec.caption != null -> spec.caption
    spec.action is KeyAction.T9One -> spec.label
    else -> spec.label
}

/**
 * Routes a long-press `'` choice from composing T9 `Key 1` (`longPress = ["1", "'"]`) to the T9
 * syllable separator (`onT9One`) instead of committing top-1 + literal apostrophe.
 */
internal fun shouldRouteKeyTextToT9Separator(
    text: String,
    from: KeyAction,
    isT9Active: Boolean,
    hasComposition: Boolean,
): Boolean = isT9Active && hasComposition && from == KeyAction.T9One && text == "'"

/**
 * Pure-Kotlin upward-flick gesture state machine and neighbor-slide guards for T9 keys.
 *
 * Zero `android.*` dependencies so thresholds, directional cones, hysteresis, and safety guards
 * are deterministically verified by JVM unit tests.
 */
internal object T9FlickGesture {
    /** tan(35°): requires `|dx| <= -dy * 0.70` so sideways/diagonal slides never misfire flick-up. */
    const val CONE_TAN = 0.70f

    fun triggerThresholdPx(touchSlopPx: Float, density: Float, compact: Boolean): Float =
        max(touchSlopPx * 1.5f, (if (compact) 14f else 18f) * density)

    /** 8-10 dp hysteresis band below [triggerThresholdPx] prevents hand-tremor oscillation. */
    fun cancelThresholdPx(density: Float, compact: Boolean): Float =
        (if (compact) 6f else 8f) * density

    /** True while finger is moving within the upward `±35°` cone beyond touch slop. */
    fun inUpwardCone(dx: Float, dy: Float, touchSlopPx: Float): Boolean =
        dy < -touchSlopPx && abs(dx) <= -dy * CONE_TAN

    fun shouldTriggerFlick(
        dx: Float,
        dy: Float,
        touchSlopPx: Float,
        density: Float,
        compact: Boolean,
    ): Boolean =
        dy <= -triggerThresholdPx(touchSlopPx, density, compact) && abs(dx) <= -dy * CONE_TAN

    fun shouldCancelFlick(dy: Float, density: Float, compact: Boolean): Boolean =
        dy > -cancelThresholdPx(density, compact)

    /** Neighbour-slide guard: forbids sliding out of segmented controls, Space, Backspace, or Enter. */
    fun canSlideFrom(action: KeyAction, kind: KeyKind): Boolean =
        kind != KeyKind.SEGMENTED &&
            action != KeyAction.Space &&
            action != KeyAction.Backspace &&
            action != KeyAction.Enter

    /** Neighbour-slide guard: forbids sliding into segmented controls, Backspace, Space, Enter, or ClearComposition. */
    fun canSlideInto(action: KeyAction, kind: KeyKind): Boolean =
        kind != KeyKind.SEGMENTED &&
            action != KeyAction.Backspace &&
            action != KeyAction.Space &&
            action != KeyAction.Enter &&
            action != KeyAction.ClearComposition
}

/**
 * Pure-Kotlin 5-column aligned grid geometry engine for `KeyboardLayout.columnGrid == true`
 * (Chinese T9 main keypad and T9 big-key number pad).
 *
 * Layout model:
 * - `SIDE` pane occupies `(Col 0, Row 0..scrollRows-1)` and scrolls independently.
 * - All main keys (including `Col 0 Row 3` and `rowSpan = 2` right-column `Enter`) live in
 *   [PANE_FIXED], eliminating cross-pane clipping and `paneAt` dead zones.
 */
internal object ColumnGridGeometry {
    const val PANE_FIXED = -1
    const val PANE_MAIN = 0
    const val PANE_SIDE = 1

    const val SIDE_MARGIN_DP = 4f
    const val KEY_GAP_DP = 6f
    const val MIN_SIDE_ROW_HEIGHT_DP = 26f
    const val DEFAULT_COMPACT_ROW_SCALE = 0.75f
    const val PASTEL_RAIL_INSET_X_DP = 2.5f
    const val T9_RAIL_TEXT_MARGIN_DP = 5f
    const val SIDE_THUMB_WIDTH_DP = 2f

    data class Cell(
        val spec: KeySpec,
        val rowIdx: Int,
        val colIdx: Int,
        val rowSpan: Int,
        val leftDp: Float,
        val topDp: Float,
        val rightDp: Float,
        val bottomDp: Float,
        val pane: Int,
    ) {
        val widthDp: Float get() = rightDp - leftDp
        val heightDp: Float get() = bottomDp - topDp
        val centerXDp: Float get() = (leftDp + rightDp) / 2f
        val centerYDp: Float get() = (topDp + bottomDp) / 2f
    }

    data class Result(
        val padVDp: Float,
        val rowGapDp: Float,
        val rowScale: Float,
        val totalHeightDp: Float,
        val viewportTopDp: Float,
        val viewportBottomDp: Float,
        val sideLeftDp: Float,
        val sideRightDp: Float,
        val mainLeftDp: Float,
        val mainRightDp: Float,
        val sideDividerXDp: Float,
        val sideThumbLeftDp: Float,
        val sideThumbRightDp: Float,
        val sideContentHeightDp: Float,
        val mainColLeftDp: List<Float>,
        val mainColRightDp: List<Float>,
        val rowTopDp: List<Float>,
        val rowBottomDp: List<Float>,
        val sideCells: List<Cell>,
        val mainCells: List<Cell>,
    ) {
        val allCells: List<Cell> get() = sideCells + mainCells

        /** Pure-Kotlin equivalent of [KeyboardView.paneAt] for `columnGrid == true`. */
        fun paneAt(xDp: Float, yDp: Float, hasSide: Boolean): Int =
            if (hasSide && xDp < sideDividerXDp && yDp < viewportBottomDp + rowGapDp / 2f) {
                PANE_SIDE
            } else {
                PANE_FIXED
            }

        /** Available text width inside a `Skins.PASTEL` bordered T9 sidebar item. */
        fun pastelSideTextRoomDp(): Float =
            max(0f, (sideRightDp - sideLeftDp) - 2f * PASTEL_RAIL_INSET_X_DP - T9_RAIL_TEXT_MARGIN_DP)
    }

    fun rowScaleFor(layout: KeyboardLayout, compact: Boolean, heightScale: Float): Float {
        val compactBase = layout.compactRowScale ?: DEFAULT_COMPACT_ROW_SCALE
        return (if (compact) compactBase else 1f) * heightScale
    }

    fun padVDp(compact: Boolean): Float = if (compact) 6f else 8f

    fun rowGapDp(compact: Boolean): Float = if (compact) 6f else 8f

    fun sideRowHeightDp(row: RowSpec, rowScale: Float): Float =
        max(MIN_SIDE_ROW_HEIGHT_DP, row.heightDp * rowScale)

    fun totalHeightDp(layout: KeyboardLayout, compact: Boolean, heightScale: Float): Float {
        if (layout.rows.isEmpty()) return 0f
        val rowScale = rowScaleFor(layout, compact, heightScale)
        val padV = padVDp(compact)
        val rowGap = rowGapDp(compact)
        var h = padV * 2f
        for (i in layout.rows.indices) {
            h += layout.rows[i].heightDp * rowScale
            if (i + 1 < layout.rows.size) h += rowGap
        }
        return h
    }

    fun compute(
        widthDp: Float,
        layout: KeyboardLayout,
        compact: Boolean,
        heightScale: Float,
    ): Result {
        val rowScale = rowScaleFor(layout, compact, heightScale)
        val padV = padVDp(compact)
        val rowGap = rowGapDp(compact)
        val rows = layout.rows
        val rowTops = ArrayList<Float>(rows.size)
        val rowBottoms = ArrayList<Float>(rows.size)
        var y = padV
        for (i in rows.indices) {
            rowTops += y
            val bottom = y + rows[i].heightDp * rowScale
            rowBottoms += bottom
            y = bottom + if (i + 1 < rows.size) rowGap else 0f
        }
        val totalHeight = if (rows.isEmpty()) 0f else rowBottoms.last() + padV
        val scrollRows = layout.scrollRows.coerceIn(0, rows.size)
        val viewportTop = if (rows.isNotEmpty() && scrollRows > 0) rowTops[0] else 0f
        val viewportBottom = if (rows.isNotEmpty() && scrollRows > 0) rowBottoms[scrollRows - 1] else 0f

        val avail = max(0f, widthDp - 2f * SIDE_MARGIN_DP)
        val hasSide = layout.side.isNotEmpty() || layout.sideWidthDp > 0f
        val sideLeft = SIDE_MARGIN_DP
        val sideRight = if (hasSide) sideLeft + layout.sideWidthDp else sideLeft
        val railGap = if (hasSide) layout.sideMainGapDp else 0f
        val mainLeft = sideRight + railGap
        val mainRight = SIDE_MARGIN_DP + avail
        val mainWidth = max(0f, mainRight - mainLeft)
        val sideDividerX = (sideRight + mainLeft) / 2f
        val thumbLeft = sideDividerX - SIDE_THUMB_WIDTH_DP / 2f
        val thumbRight = thumbLeft + SIDE_THUMB_WIDTH_DP

        val weights = layout.mainColumnWeights.ifEmpty { List(4) { 1f } }
        val mainColCount = weights.size
        val weightSum = weights.sum().coerceAtLeast(1e-6f)
        val netMain = max(0f, mainWidth - KEY_GAP_DP * max(0, mainColCount - 1))
        val mainColLeft = ArrayList<Float>(mainColCount)
        val mainColRight = ArrayList<Float>(mainColCount)
        var cx = mainLeft
        for (c in 0 until mainColCount) {
            val cw = netMain * weights[c] / weightSum
            mainColLeft += cx
            mainColRight += cx + cw
            cx += cw + KEY_GAP_DP
        }

        val sideCells = ArrayList<Cell>(layout.side.size)
        var sideContentH = 0f
        if (hasSide && layout.side.isNotEmpty()) {
            val sideGap = layout.sideRowGapDp * rowScale
            var cy = viewportTop
            for ((idx, sRow) in layout.side.withIndex()) {
                val sh = sideRowHeightDp(sRow, rowScale)
                val spec = sRow.keys.firstOrNull()
                if (spec != null) {
                    sideCells += Cell(
                        spec = spec,
                        rowIdx = idx,
                        colIdx = 0,
                        rowSpan = 1,
                        leftDp = sideLeft,
                        topDp = cy,
                        rightDp = sideRight,
                        bottomDp = cy + sh,
                        pane = PANE_SIDE,
                    )
                }
                cy += sh + sideGap
            }
            sideContentH = max(0f, cy - sideGap - viewportTop)
        }

        val totalCols = (if (hasSide) 1 else 0) + mainColCount
        val occupied = Array(rows.size) { BooleanArray(totalCols) }
        if (hasSide) {
            for (r in 0 until scrollRows) {
                occupied[r][0] = true
            }
        }
        fun colLeft(colIdx: Int): Float = if (hasSide) {
            if (colIdx == 0) sideLeft else mainColLeft[colIdx - 1]
        } else {
            mainColLeft[colIdx]
        }
        fun colRight(colIdx: Int): Float = if (hasSide) {
            if (colIdx == 0) sideRight else mainColRight[colIdx - 1]
        } else {
            mainColRight[colIdx]
        }

        val mainCells = ArrayList<Cell>()
        for (r in rows.indices) {
            val rowKeys = rows[r].keys
            if (rowKeys.isEmpty()) continue
            val freeCols = (0 until totalCols).filter { !occupied[r][it] }
            if (freeCols.isEmpty()) continue

            if (r >= scrollRows) {
                var keyStart = 0
                var restCols = freeCols
                if (hasSide && freeCols.first() == 0) {
                    val leftKey = rowKeys[0]
                    val span = leftKey.rowSpan.coerceIn(1, rows.size - r)
                    for (rr in r until (r + span)) occupied[rr][0] = true
                    mainCells += Cell(
                        spec = leftKey,
                        rowIdx = r,
                        colIdx = 0,
                        rowSpan = span,
                        leftDp = sideLeft,
                        topDp = rowTops[r],
                        rightDp = sideRight,
                        bottomDp = rowBottoms[r + span - 1],
                        pane = PANE_FIXED,
                    )
                    keyStart = 1
                    restCols = freeCols.drop(1)
                }
                val restKeys = rowKeys.drop(keyStart)
                if (restKeys.isNotEmpty() && restCols.isNotEmpty()) {
                    val spanLeft = colLeft(restCols.first())
                    val spanRight = colRight(restCols.last())
                    val netSpan = max(0f, (spanRight - spanLeft) - KEY_GAP_DP * max(0, restKeys.size - 1))
                    val fillSum = restKeys
                        .sumOf { (if (it.fill > 0f) it.fill else 1f).toDouble() }
                        .toFloat()
                        .coerceAtLeast(1e-6f)
                    var x = spanLeft
                    for ((i, k) in restKeys.withIndex()) {
                        val f = if (k.fill > 0f) k.fill else 1f
                        val kw = netSpan * f / fillSum
                        val span = k.rowSpan.coerceIn(1, rows.size - r)
                        val assignedCol = restCols.getOrElse(i) { restCols.last() }
                        for (rr in r until (r + span)) {
                            if (i < restCols.size) occupied[rr][restCols[i]] = true
                        }
                        mainCells += Cell(
                            spec = k,
                            rowIdx = r,
                            colIdx = assignedCol,
                            rowSpan = span,
                            leftDp = x,
                            topDp = rowTops[r],
                            rightDp = x + kw,
                            bottomDp = rowBottoms[r + span - 1],
                            pane = PANE_FIXED,
                        )
                        x += kw + KEY_GAP_DP
                    }
                }
            } else {
                val count = min(rowKeys.size, freeCols.size)
                for (i in 0 until count) {
                    val k = rowKeys[i]
                    val colIdx = freeCols[i]
                    val span = k.rowSpan.coerceIn(1, rows.size - r)
                    for (rr in r until (r + span)) occupied[rr][colIdx] = true
                    mainCells += Cell(
                        spec = k,
                        rowIdx = r,
                        colIdx = colIdx,
                        rowSpan = span,
                        leftDp = colLeft(colIdx),
                        topDp = rowTops[r],
                        rightDp = colRight(colIdx),
                        bottomDp = rowBottoms[r + span - 1],
                        pane = PANE_FIXED,
                    )
                }
            }
        }

        return Result(
            padVDp = padV,
            rowGapDp = rowGap,
            rowScale = rowScale,
            totalHeightDp = totalHeight,
            viewportTopDp = viewportTop,
            viewportBottomDp = viewportBottom,
            sideLeftDp = sideLeft,
            sideRightDp = sideRight,
            mainLeftDp = mainLeft,
            mainRightDp = mainRight,
            sideDividerXDp = sideDividerX,
            sideThumbLeftDp = thumbLeft,
            sideThumbRightDp = thumbRight,
            sideContentHeightDp = sideContentH,
            mainColLeftDp = mainColLeft,
            mainColRightDp = mainColRight,
            rowTopDp = rowTops,
            rowBottomDp = rowBottoms,
            sideCells = sideCells,
            mainCells = mainCells,
        )
    }
}
