package link.socie.ime.ui

import android.annotation.SuppressLint
import android.content.Context
import android.graphics.Canvas
import android.graphics.Paint
import android.graphics.Path
import android.graphics.Rect
import android.graphics.RectF
import android.graphics.Typeface
import android.graphics.drawable.Drawable
import android.os.Handler
import android.os.Looper
import android.view.HapticFeedbackConstants
import android.view.MotionEvent
import android.view.SoundEffectConstants
import android.view.VelocityTracker
import android.view.View
import android.view.ViewConfiguration
import android.widget.OverScroller
import link.socie.ime.R
import kotlin.math.abs
import kotlin.math.max
import kotlin.math.min

/** CJK punctuation and full-width forms, which sit off-centre in their em box. */
fun isFullWidthPunctuation(text: String): Boolean = text.isNotEmpty() && text.all { ch ->
    ch in '　'..'〿' || ch in '！'..'･' || ch in '‘'..'‟' ||
        ch == '…' || ch == '—' || ch == '·'
}

/** A placeholder cell that pads the last row of a grid: neither drawn nor touchable. */
val KeySpec.isPlaceholder: Boolean
    get() = label == null && icon == null && action is KeyAction.Text && (action as KeyAction.Text).text.isEmpty()

/**
 * Draws every key itself and handles touch: press preview, long-press choices and menus, backspace
 * repeat, swipe left on backspace to clear the pinyin, swipe on the space bar to move the cursor,
 * and the symbol panels' scrolling grids (with fling, section titles and a second list column).
 */
@SuppressLint("ViewConstructor")
class KeyboardView(context: Context, private val listener: Listener) : View(context) {

    interface Listener {
        fun onKey(action: KeyAction)
        /** Fired repeatedly while Backspace is held down (distinct from a single tap). */
        fun onBackspaceRepeat() { onKey(KeyAction.Backspace) }
        /** A long-press choice or a corner hint, from the key whose action is [from]. */
        fun onKeyText(text: String, from: KeyAction)
        fun onCursorStep(step: Int)
        fun onClearComposition()
        fun hapticsEnabled(): Boolean
        fun soundEnabled(): Boolean = false
        /** The grid was scrolled by hand so that section [index] is now the one at the top. */
        fun onSectionScrolled(index: Int) {}
        /** The menu a long press on a [KeySpec.menu] key opens, or null for none. */
        fun keyMenu(action: KeyAction): PopupOverlay.Menu? = null
        fun onKeyMenuPicked(action: KeyAction, index: Int) {}
    }

    private class Key(val spec: KeySpec, val rect: RectF, val pane: Int) {
        val touchable get() = spec.kind != KeyKind.HEADER && !spec.isPlaceholder
    }

    private enum class Mode { PRESS, LONG, MENU, SPACE_SWIPE, BACK_CLEAR, SCROLL, FLICK_UP }

    private class Touch(val pointerId: Int, var key: Key?, val pane: Int, val downX: Float, val downY: Float) {
        var mode = Mode.PRESS
        var lastX = downX
        var lastY = downY
        var stepAnchorX = downX
    }

    var overlay: PopupOverlay? = null

    var theme: KeyboardTheme = Skins.of(Skins.COSMIC, false)
        set(value) {
            field = value
            invalidate()
        }

    var layout: KeyboardLayout = KeyboardLayout(emptyList())
        set(value) {
            if (value == field) return
            val old = field
            val heightChanges = contentHeightPx(value) != contentHeightPx(old)
            val keep = value.scrollKey != null && value.scrollKey == old.scrollKey
            val prevTouch = touch
            val prevKey = prevTouch?.key
            val prevPressed = pressedKey
            val canPreserveTouch = prevTouch != null &&
                !heightChanges &&
                old.columnGrid == value.columnGrid &&
                old.scrollRows == value.scrollRows &&
                hasSidePane(old) == hasSidePane(value) &&
                old.sideWidthDp == value.sideWidthDp &&
                old.sideMainGapDp == value.sideMainGapDp &&
                old.mainColumnWeights == value.mainColumnWeights &&
                (prevTouch.mode == Mode.PRESS || prevTouch.mode == Mode.LONG || prevTouch.mode == Mode.FLICK_UP)
            field = value
            scroller.forceFinished(true)
            if (!keep) {
                scroll.fill(0f)
                currentSection = -1
                pendingSection = -1
            }
            rebuildKeys()
            if (canPreserveTouch && prevKey != null) {
                val matched = keys.firstOrNull { k ->
                    k.pane == prevKey.pane &&
                        k.spec.action == prevKey.spec.action &&
                        k.touchable &&
                        (prevTouch.mode != Mode.LONG || k.spec.longPress == prevKey.spec.longPress) &&
                        (prevTouch.mode != Mode.FLICK_UP || k.spec.flickUp == prevKey.spec.flickUp)
                }
                if (matched != null) {
                    prevTouch.key = matched
                    if (prevPressed != null) pressedKey = matched
                } else {
                    cancelTouch()
                }
            } else {
                cancelTouch()
            }
            if (heightChanges) requestLayout()
            invalidate()
        }

    private val density = resources.displayMetrics.density
    private fun dp(v: Float) = v * density

    private val keys = ArrayList<Key>()
    private var viewportTop = 0f
    private var viewportBottom = 0f
    /** Per scrolling pane ([MAIN], [SIDE]): offset, content height and horizontal extent. */
    private val scroll = FloatArray(2)
    private val contentH = FloatArray(2)
    private val paneLeft = FloatArray(2)
    private val paneRight = FloatArray(2)
    /** Top of each main-pane scrolling row, relative to the top of its content. */
    private var rowTops = FloatArray(0)
    private var currentSection = -1
    private var pendingSection = -1

    private val mainHandler = Handler(Looper.getMainLooper())
    private val viewConfig = ViewConfiguration.get(context)
    private val touchSlop = viewConfig.scaledTouchSlop.toFloat()
    private val scroller = OverScroller(context)
    private var velocity: VelocityTracker? = null
    private var flingPane = MAIN
    private var touch: Touch? = null
    private var pressedKey: Key? = null
    private var repeatCount = 0

    private val fillPaint = Paint(Paint.ANTI_ALIAS_FLAG)
    private val strokePaint = Paint(Paint.ANTI_ALIAS_FLAG).apply { style = Paint.Style.STROKE }
    private val textPaint = Paint(Paint.ANTI_ALIAS_FLAG)
    private val icons = HashMap<KeyIcon, Drawable>()
    private var pastelBackspaceIcon: Drawable? = null
    private var pastelSymbolIcon: Drawable? = null
    private val hintTypeface: Typeface = Typeface.create("sans-serif-medium", Typeface.NORMAL)
    private val keyPath = Path()
    private val keyRadii = FloatArray(8)
    private val railClipPath = Path()
    private val railClipRadii = FloatArray(8)
    private val bounds = Rect()
    private val tmp = RectF()
    private val tmp2 = RectF()
    private val railRect = RectF()

    private val longPressRunnable = Runnable { onLongPress() }
    private val repeatRunnable = object : Runnable {
        override fun run() {
            val t = touch
            if (t == null || t.mode != Mode.PRESS || t.key?.spec?.action != KeyAction.Backspace) {
                mainHandler.removeCallbacks(this)
                return
            }
            dispatchBackspaceEvent(listener, isRepeat = true)
            val after = touch
            if (after !== t || after.mode != Mode.PRESS || after.key?.spec?.action != KeyAction.Backspace) {
                mainHandler.removeCallbacks(this)
                return
            }
            repeatCount++
            mainHandler.postDelayed(this, max(30L, 80L - repeatCount * 5L))
        }
    }

    init {
        isHapticFeedbackEnabled = true
    }

    // ---------------------------------------------------------------- geometry

    /** Landscape: shorter rows and tighter spacing, so the keyboard leaves the app about half the screen. */
    var compact: Boolean = false
        set(value) {
            if (value == field) return
            field = value
            scroller.forceFinished(true)
            scroll.fill(0f)
            // Columns change with the width: come back to the same section, not the same pixel.
            pendingSection = currentSection
            cancelTouch()
            rebuildKeys()
            requestLayout()
            invalidate()
        }

    /** User-selected keyboard height multiplier (0.88 compact / 1.0 normal / 1.12 comfortable). */
    var heightScale: Float = 1f
        set(value) {
            val clamped = value.coerceIn(0.80f, 1.25f)
            if (clamped == field) return
            field = clamped
            scroller.forceFinished(true)
            scroll.fill(0f)
            pendingSection = currentSection
            cancelTouch()
            rebuildKeys()
            requestLayout()
            invalidate()
        }

    private val rowScale get() = (if (compact) 0.75f else 1f) * heightScale
    private val padV get() = dp(if (compact) 6f else 8f)
    private val rowGap get() = dp(if (compact) 6f else 8f)

    private fun rowHeight(row: RowSpec) = dp(row.heightDp * rowScale)

    private fun viewportHeight(l: KeyboardLayout) = dp(l.viewportHeightDp * rowScale)

    private fun contentHeightPx(l: KeyboardLayout): Float {
        if (l.rows.isEmpty()) return 0f
        if (l.columnGrid) return dp(ColumnGridGeometry.totalHeightDp(l, compact, heightScale))
        var h = padV * 2
        val fixed = l.rows.drop(l.scrollRows)
        if (l.scrollRows > 0) h += viewportHeight(l) + rowGap
        h += fixed.sumOf { rowHeight(it).toDouble() }.toFloat() + max(0, fixed.size - 1) * rowGap
        return h
    }

    override fun onMeasure(widthMeasureSpec: Int, heightMeasureSpec: Int) {
        val w = MeasureSpec.getSize(widthMeasureSpec)
        setMeasuredDimension(w, keysHeightPx())
    }

    /** Height of the current layout in the current (portrait or compact) metrics. */
    fun keysHeightPx(): Int = contentHeightPx(layout).toInt()

    override fun onSizeChanged(w: Int, h: Int, oldw: Int, oldh: Int) {
        rebuildKeys()
    }

    private fun hasSidePane(l: KeyboardLayout): Boolean = l.side.isNotEmpty() || l.sideWidthDp > 0f

    private fun rebuildKeys() {
        keys.clear()
        val w = width.toFloat()
        if (w <= 0f || layout.rows.isEmpty()) return
        if (layout.columnGrid) {
            val geom = ColumnGridGeometry.compute(w / density, layout, compact, heightScale)
            viewportTop = dp(geom.viewportTopDp)
            viewportBottom = dp(geom.viewportBottomDp)
            paneLeft[SIDE] = dp(geom.sideLeftDp)
            paneRight[SIDE] = dp(geom.sideRightDp)
            paneLeft[MAIN] = dp(geom.mainLeftDp)
            paneRight[MAIN] = dp(geom.mainRightDp)
            contentH[SIDE] = dp(geom.sideContentHeightDp)
            contentH[MAIN] = 0f
            rowTops = FloatArray(0)
            for (cell in geom.sideCells) {
                keys += Key(
                    cell.spec,
                    RectF(dp(cell.leftDp), dp(cell.topDp), dp(cell.rightDp), dp(cell.bottomDp)),
                    SIDE,
                )
            }
            for (cell in geom.mainCells) {
                keys += Key(
                    cell.spec,
                    RectF(dp(cell.leftDp), dp(cell.topDp), dp(cell.rightDp), dp(cell.bottomDp)),
                    FIXED,
                )
            }
            for (p in 0..1) scroll[p] = scroll[p].coerceIn(0f, maxScroll(p))
            if (pendingSection >= 0) {
                val s = pendingSection
                pendingSection = -1
                scrollToSection(s)
            }
            return
        }
        val side = dp(4f)
        val avail = w - 2 * side
        val unit = (avail - 9 * dp(6f)) / 10f
        val rows = layout.rows
        var y = padV
        if (layout.scrollRows > 0) {
            viewportTop = y
            viewportBottom = y + viewportHeight(layout)
            var mainLeft = side
            var mainWidth = avail
            if (hasSidePane(layout)) {
                val sw = dp(layout.sideWidthDp)
                paneLeft[SIDE] = side
                paneRight[SIDE] = side + sw
                val gap = dp(layout.sideRowGapDp * rowScale)
                var cy = y
                for (row in layout.side) {
                    placeRow(row, cy, side, sw, unit, SIDE)
                    cy += rowHeight(row) + gap
                }
                contentH[SIDE] = if (layout.side.isEmpty()) 0f else max(0f, cy - gap - y)
                // Room for the divider between the list and the grid.
                mainLeft = side + sw + dp(12f)
                mainWidth = avail - sw - dp(12f)
            } else {
                contentH[SIDE] = 0f
            }
            paneLeft[MAIN] = mainLeft
            paneRight[MAIN] = mainLeft + mainWidth
            val gap = dp(layout.scrollRowGapDp * rowScale)
            rowTops = FloatArray(layout.scrollRows)
            var cy = y
            for (i in 0 until layout.scrollRows) {
                rowTops[i] = cy - y
                placeRow(rows[i], cy, mainLeft, mainWidth, unit, MAIN)
                cy += rowHeight(rows[i]) + gap
            }
            contentH[MAIN] = cy - gap - y
            y = viewportBottom + rowGap
        } else {
            viewportTop = 0f
            viewportBottom = 0f
            contentH.fill(0f)
            rowTops = FloatArray(0)
        }
        for (i in layout.scrollRows until rows.size) {
            placeRow(rows[i], y, side, avail, unit, FIXED)
            y += rowHeight(rows[i]) + rowGap
        }
        for (p in 0..1) scroll[p] = scroll[p].coerceIn(0f, maxScroll(p))
        if (pendingSection >= 0) {
            val s = pendingSection
            pendingSection = -1
            scrollToSection(s)
        }
    }

    private fun placeRow(row: RowSpec, top: Float, left: Float, avail: Float, unit: Float, pane: Int) {
        val n = row.keys.size
        if (n == 0) return
        val keyGap = dp(6f)
        val gap = dp(row.gapDp)
        var fixed = 0f
        var fillSum = 0f
        for (k in row.keys) {
            if (k.fill > 0f) fillSum += k.fill else fixed += k.units * unit + (k.units - 1f) * keyGap
        }
        val remaining = avail - fixed - gap * (n - 1)
        var x = left + if (fillSum <= 0f) max(0f, remaining) / 2f else 0f
        val h = rowHeight(row)
        for (k in row.keys) {
            val kw = if (k.fill > 0f) max(0f, remaining) * k.fill / fillSum else k.units * unit + (k.units - 1f) * keyGap
            keys += Key(k, RectF(x, top, x + kw, top + h), pane)
            x += kw + gap
        }
    }

    private fun maxScroll(pane: Int): Float {
        if (pane == MAIN && !layout.mainScrollable) return 0f
        val raw = contentH[pane] - (viewportBottom - viewportTop)
        return if (raw <= dp(1f)) 0f else raw
    }

    private fun visibleRect(k: Key, out: RectF): RectF {
        out.set(k.rect)
        if (k.pane >= 0) out.offset(0f, -scroll[k.pane])
        return out
    }

    private fun paneAt(x: Float, y: Float): Int {
        if (layout.columnGrid) {
            return if (hasSidePane(layout) &&
                x < (paneRight[SIDE] + paneLeft[MAIN]) / 2f &&
                y < viewportBottom + rowGap / 2f
            ) {
                SIDE
            } else {
                FIXED
            }
        }
        if (layout.scrollRows == 0 || y >= viewportBottom + rowGap / 2f) return FIXED
        return if (hasSidePane(layout) && x < (paneRight[SIDE] + paneLeft[MAIN]) / 2f) SIDE else MAIN
    }

    private fun keyAt(x: Float, y: Float): Key? {
        val pane = paneAt(x, y)
        val nonScrollingMain = pane == MAIN && maxScroll(MAIN) <= 0f
        // Rows of the fixed part (and non-scrolling T9 MAIN pane) sit 8 dp apart; grid cells 4 dp or less.
        val slackY = if (pane == FIXED || nonScrollingMain) rowGap / 2f else dp(3f)
        val slackX = if (pane == FIXED || nonScrollingMain) Float.MAX_VALUE else dp(3f)
        var best: Key? = null
        var bestDist = Float.MAX_VALUE
        for (k in keys) {
            if (k.pane != pane || !k.touchable) continue
            val r = visibleRect(k, tmp)
            if (pane >= 0 && (r.bottom < viewportTop || r.top > viewportBottom)) continue
            val dy = when {
                y < r.top -> r.top - y
                y > r.bottom -> y - r.bottom
                else -> 0f
            }
            if (dy > slackY) continue
            val dx = when {
                x < r.left -> r.left - x
                x > r.right -> x - r.right
                else -> 0f
            }
            if (dx > slackX) continue
            val d = dx + 2f * dy
            if (d < bestDist) {
                bestDist = d
                best = k
            }
        }
        return best
    }

    // ---------------------------------------------------------------- scrolling

    private fun setScroll(pane: Int, value: Float, byUser: Boolean) {
        val v = value.coerceIn(0f, maxScroll(pane))
        if (v == scroll[pane]) return
        scroll[pane] = v
        invalidate()
        if (byUser && pane == MAIN) updateSection()
    }

    private fun updateSection() {
        val sections = layout.sections
        if (sections.isEmpty() || rowTops.isEmpty()) return
        val y = scroll[MAIN] + dp(2f)
        var index = 0
        for ((i, row) in sections.withIndex()) {
            if (row < rowTops.size && rowTops[row] <= y) index = i
        }
        if (index != currentSection) {
            currentSection = index
            listener.onSectionScrolled(index)
        }
    }

    /** Brings section [index] to the top of the grid (as far as the grid scrolls). */
    fun scrollToSection(index: Int) {
        if (keys.isEmpty() || rowTops.isEmpty()) {
            pendingSection = index
            return
        }
        val row = layout.sections.getOrNull(index) ?: return
        scroller.forceFinished(true)
        scroll[MAIN] = rowTops.getOrElse(row) { 0f }.coerceIn(0f, maxScroll(MAIN))
        currentSection = index
        invalidate()
    }

    /** Back to the top of the main grid, keeping the side list where it is. */
    fun scrollMainToTop() {
        scroller.forceFinished(true)
        scroll[MAIN] = 0f
        invalidate()
    }

    /** Back to the top of the side list (e.g. when T9 locked syllable count changes). */
    fun scrollSideToTop() {
        if (flingPane == SIDE) scroller.forceFinished(true)
        if (scroll[SIDE] != 0f) {
            scroll[SIDE] = 0f
            invalidate()
        }
    }

    override fun computeScroll() {
        if (scroller.computeScrollOffset()) {
            setScroll(flingPane, scroller.currY.toFloat(), byUser = true)
            postInvalidateOnAnimation()
        }
    }

    private fun fling(t: Touch) {
        val v = velocity ?: return
        v.computeCurrentVelocity(1000, viewConfig.scaledMaximumFlingVelocity.toFloat())
        val vy = v.getYVelocity(t.pointerId)
        if (abs(vy) < viewConfig.scaledMinimumFlingVelocity) return
        flingPane = t.pane
        scroller.fling(0, scroll[t.pane].toInt(), 0, (-vy).toInt(), 0, 0, 0, maxScroll(t.pane).toInt())
        postInvalidateOnAnimation()
    }

    // ---------------------------------------------------------------- drawing

    override fun onDraw(canvas: Canvas) {
        canvas.drawColor(theme.board)
        val w = width.toFloat()
        val railCard = layout.scrollRows > 0 && hasSidePane(layout) && theme.t9RailCardBg != null
        if (railCard) {
            railRect.set(paneLeft[SIDE], viewportTop, paneRight[SIDE], viewportBottom)
            val railR = dp(theme.radiusDp)
            val railBoost = theme.cornerBoostRadiusDp?.let { min(dp(it), railRect.width() * 0.42f) }
            val railCorner = if (!layout.mainScrollable) KeyCorner.TOP_LEFT else KeyCorner.NORMAL
            fillPaint.color = theme.t9RailCardBg!!
            drawKeyShape(canvas, railRect, railCorner, railR, railBoost, fillPaint)
            theme.keyBorder?.let { border ->
                val sw = dp(theme.keyBorderWidthDp)
                strokePaint.color = border
                strokePaint.strokeWidth = sw
                tmp.set(railRect)
                tmp.inset(sw / 2f, sw / 2f)
                drawKeyShape(canvas, tmp, railCorner, railR, railBoost, strokePaint)
            }
            val clipInset = if (theme.keyBorder != null) dp(theme.keyBorderWidthDp) else dp(1f)
            tmp.set(railRect)
            tmp.inset(clipInset, clipInset)
            val innerR = max(0f, railR - clipInset)
            val innerBoost = railBoost?.let { max(0f, it - clipInset) }
            railClipRadii.fill(innerR)
            if (innerBoost != null && railCorner != KeyCorner.NORMAL) {
                when (railCorner) {
                    KeyCorner.TOP_LEFT -> { railClipRadii[0] = innerBoost; railClipRadii[1] = innerBoost }
                    KeyCorner.TOP_RIGHT -> { railClipRadii[2] = innerBoost; railClipRadii[3] = innerBoost }
                    KeyCorner.BOTTOM_RIGHT -> { railClipRadii[4] = innerBoost; railClipRadii[5] = innerBoost }
                    KeyCorner.BOTTOM_LEFT -> { railClipRadii[6] = innerBoost; railClipRadii[7] = innerBoost }
                    KeyCorner.NORMAL -> Unit
                }
            }
            railClipPath.reset()
            railClipPath.addRoundRect(tmp, railClipRadii, Path.Direction.CW)
        }
        for (k in keys) {
            if (k.spec.isPlaceholder) continue
            val r = visibleRect(k, tmp2)
            if (k.pane >= 0) {
                if (r.bottom < viewportTop || r.top > viewportBottom) continue
                canvas.save()
                if (k.pane == SIDE && railCard) {
                    canvas.clipPath(railClipPath)
                    tmp.set(r)
                    tmp.inset(dp(if (layout.columnGrid) ColumnGridGeometry.PASTEL_RAIL_INSET_X_DP else 3.5f), dp(1f))
                    drawKey(canvas, k, RectF(tmp))
                } else {
                    canvas.clipRect(paneLeft[k.pane] - dp(2f), viewportTop, paneRight[k.pane] + dp(2f), viewportBottom + dp(2f))
                    drawKey(canvas, k, RectF(r))
                }
                canvas.restore()
            } else {
                drawKey(canvas, k, RectF(r))
            }
        }
        if (layout.scrollRows > 0) {
            if (hasSidePane(layout)) {
                val dividerX = (paneRight[SIDE] + paneLeft[MAIN]) / 2f
                if (!railCard) {
                    fillPaint.color = theme.sep
                    canvas.drawRect(dividerX - dp(0.5f), viewportTop, dividerX + dp(0.5f), viewportBottom, fillPaint)
                }
                val thumbX = if (layout.columnGrid) {
                    dividerX - dp(ColumnGridGeometry.SIDE_THUMB_WIDTH_DP / 2f)
                } else {
                    paneRight[SIDE] + dp(1.5f)
                }
                drawThumb(canvas, SIDE, thumbX)
            }
            drawThumb(canvas, MAIN, w - dp(3f))
        }
    }

    /** A thin thumb says the pane scrolls and how far. */
    private fun drawThumb(canvas: Canvas, pane: Int, x: Float) {
        val max = maxScroll(pane)
        if (max <= 0f) return
        val track = viewportBottom - viewportTop
        val thumb = max(dp(18f), track * track / (track + max))
        val top = viewportTop + (track - thumb) * (scroll[pane] / max)
        fillPaint.color = (theme.muted and 0x00FFFFFF) or 0x99000000.toInt()
        canvas.drawRoundRect(x, top, x + dp(2f), top + thumb, dp(1f), dp(1f), fillPaint)
    }

    private fun drawKeyShape(canvas: Canvas, r: RectF, corner: KeyCorner, baseRadius: Float, boostRadius: Float?, paint: Paint) {
        if (boostRadius == null || corner == KeyCorner.NORMAL) {
            canvas.drawRoundRect(r, baseRadius, baseRadius, paint)
            return
        }
        keyRadii.fill(baseRadius)
        when (corner) {
            KeyCorner.TOP_LEFT -> { keyRadii[0] = boostRadius; keyRadii[1] = boostRadius }
            KeyCorner.TOP_RIGHT -> { keyRadii[2] = boostRadius; keyRadii[3] = boostRadius }
            KeyCorner.BOTTOM_RIGHT -> { keyRadii[4] = boostRadius; keyRadii[5] = boostRadius }
            KeyCorner.BOTTOM_LEFT -> { keyRadii[6] = boostRadius; keyRadii[7] = boostRadius }
            KeyCorner.NORMAL -> Unit
        }
        keyPath.reset()
        keyPath.addRoundRect(r, keyRadii, Path.Direction.CW)
        canvas.drawPath(keyPath, paint)
    }

    private fun drawKey(canvas: Canvas, k: Key, r: RectF) {
        val t = theme
        val spec = k.spec
        val minDim = min(r.width(), r.height())
        val radius = min(dp(t.radiusDp), minDim * 0.42f)
        val boostRadius = t.cornerBoostRadiusDp?.let { min(dp(it), minDim * 0.56f) }
        val pressed = k === pressedKey
        when (spec.kind) {
            KeyKind.HEADER -> return drawHeader(canvas, spec, r, inSideRail = k.pane == SIDE)
            KeyKind.SEGMENTED -> return drawSegmented(canvas, spec, r)
            KeyKind.LIST, KeyKind.LIST_ON -> return drawListItem(canvas, spec, r, pressed)
            KeyKind.BARE -> {
                if (pressed) {
                    fillPaint.color = t.pressed
                    canvas.drawRoundRect(r, radius, radius, fillPaint)
                }
                drawLabel(canvas, spec, r, t.text)
                return
            }
            else -> Unit
        }
        val accent = spec.kind == KeyKind.ACCENT
        val pastel = t.pastel
        val base: Int
        val fg: Int
        if (pastel != null) {
            when (spec.tone) {
                KeyTone.SKY -> {
                    base = if (pressed) pastel.skyPressed else pastel.skyBg
                    fg = pastel.skyFg
                }
                KeyTone.APRICOT -> {
                    base = if (pressed) pastel.apricotPressed else pastel.apricotBg
                    fg = pastel.apricotFg
                }
                KeyTone.SAGE -> {
                    base = if (pressed) pastel.sagePressed else pastel.sageBg
                    fg = pastel.sageFg
                }
                KeyTone.CORAL -> {
                    base = if (pressed) pastel.coralPressed else pastel.coralBg
                    fg = pastel.coralFg
                }
                KeyTone.DEFAULT -> when {
                    accent -> {
                        base = if (pressed) pastel.coralPressed else pastel.coralBg
                        fg = pastel.coralFg
                    }
                    pressed -> {
                        base = t.pressed
                        fg = t.text
                    }
                    spec.kind == KeyKind.FN && spec.action !is KeyAction.Text -> {
                        base = t.fn
                        fg = t.text
                    }
                    else -> {
                        base = t.key
                        fg = t.text
                    }
                }
            }
        } else {
            base = when {
                accent -> t.accent
                pressed -> t.pressed
                spec.kind == KeyKind.FN -> t.fn
                else -> t.key
            }
            fg = if (accent) t.accentText else t.text
        }
        if (t.cornerKeyShadow != null && spec.corner != KeyCorner.NORMAL) {
            fillPaint.color = t.cornerKeyShadow
            tmp.set(r)
            tmp.offset(0f, dp(2f))
            drawKeyShape(canvas, tmp, spec.corner, radius, boostRadius, fillPaint)
        } else if (!accent && t.keyShadow != null) {
            fillPaint.color = t.keyShadow
            tmp.set(r)
            tmp.offset(0f, dp(1f))
            drawKeyShape(canvas, tmp, spec.corner, radius, boostRadius, fillPaint)
        }
        if (!accent && t.keyHighlight != null) {
            fillPaint.color = t.keyHighlight
            drawKeyShape(canvas, r, spec.corner, radius, boostRadius, fillPaint)
            fillPaint.color = base
            tmp.set(r.left, r.top + dp(1f), r.right, r.bottom)
            drawKeyShape(canvas, tmp, spec.corner, radius, boostRadius, fillPaint)
        } else {
            fillPaint.color = base
            drawKeyShape(canvas, r, spec.corner, radius, boostRadius, fillPaint)
        }
        if (accent && pressed && pastel == null) {
            fillPaint.color = (t.accentText and 0x00FFFFFF) or 0x33000000
            drawKeyShape(canvas, r, spec.corner, radius, boostRadius, fillPaint)
        }
        if ((t.borderAllKeys || !accent) && t.keyBorder != null) {
            val sw = dp(t.keyBorderWidthDp)
            strokePaint.color = t.keyBorder
            strokePaint.strokeWidth = sw
            tmp.set(r)
            tmp.inset(sw / 2f, sw / 2f)
            drawKeyShape(canvas, tmp, spec.corner, radius, boostRadius, strokePaint)
        }
        if (spec.kind == KeyKind.SPACE && t.spacePillColor != null && spec.icon == null) {
            val pw = min(dp(46f), r.width() * 0.44f)
            val ph = dp(6.5f)
            fillPaint.color = t.spacePillColor
            tmp.set(r.centerX() - pw / 2f, r.centerY() - ph / 2f, r.centerX() + pw / 2f, r.centerY() + ph / 2f)
            canvas.drawRoundRect(tmp, ph / 2f, ph / 2f, fillPaint)
            return
        }
        if (pastel != null && spec.action == KeyAction.ShowSymbols && spec.corner == KeyCorner.BOTTOM_LEFT) {
            drawPastelSymbolIcon(canvas, r, fg)
            return
        }
        if (pastel != null && spec.icon == KeyIcon.BACKSPACE) {
            drawPastelBackspaceIcon(canvas, r, fg)
            return
        }
        spec.icon?.let { drawIcon(canvas, it, r, fg, if (spec.rowSpan >= 2) 26f else 22f) }
        val centeredHint = t.centeredTopHints && spec.hint != null && spec.label != null && spec.caption == null
        if (centeredHint) {
            drawTopHintAndLabel(canvas, spec, spec.label!!, spec.hint!!, r, fg)
        } else {
            if (spec.label != null) drawLabel(canvas, spec, r, fg)
            spec.hint?.let { hint ->
                textPaint.typeface = hintTypeface
                // Full-width marks (、“” ？) draw small inside their em box: give them a size more.
                textPaint.textSize = dp(if (isFullWidthPunctuation(hint)) 14f else 12f)
                textPaint.color = t.muted
                // Align the ink, not the advance box, to the corner: full-width hints then sit where
                // ASCII ones do, and thin marks like ' : ; are not lost below the corner.
                textPaint.getTextBounds(hint, 0, hint.length, bounds)
                canvas.drawText(hint, r.right - dp(5f) - bounds.right, r.top + dp(4f) - bounds.top, textPaint)
            }
        }
    }

    private fun drawTopHintAndLabel(canvas: Canvas, spec: KeySpec, label: String, hint: String, r: RectF, fg: Int) {
        val t = theme
        val hintSize = ReadableTextMetrics.topHintTextPx(isFullWidthPunctuation(hint), r.height(), density)
        var bigSize = ReadableTextMetrics.clampTextPx(
            min(dp(if (spec.labelDp > 19f) 18.5f else spec.labelDp), r.height() * 0.44f),
            density,
        )
        textPaint.typeface = if (spec.mono) Typeface.MONOSPACE else Typeface.DEFAULT
        textPaint.textSize = bigSize
        var labelW = textPaint.measureText(label)
        val room = r.width() - dp(6f)
        if (labelW > room && labelW > 0f) {
            bigSize = ReadableTextMetrics.clampTextPx(bigSize * (room / labelW), density)
            textPaint.textSize = bigSize
            labelW = textPaint.measureText(label)
        }
        val bigFm = textPaint.fontMetrics
        val bigH = bigFm.descent - bigFm.ascent

        textPaint.typeface = hintTypeface
        textPaint.textSize = hintSize
        val hintW = textPaint.measureText(hint)
        val hintFm = textPaint.fontMetrics
        val hintH = hintFm.descent - hintFm.ascent

        val gap = dp(1.5f)
        val topY = r.centerY() - (hintH + gap + bigH) / 2f

        textPaint.color = t.muted
        val hx = if (isFullWidthPunctuation(hint)) {
            textPaint.getTextBounds(hint, 0, hint.length, bounds)
            r.centerX() - bounds.exactCenterX()
        } else {
            r.centerX() - hintW / 2f
        }
        canvas.drawText(hint, hx, topY - hintFm.ascent, textPaint)

        textPaint.typeface = if (spec.mono) Typeface.MONOSPACE else Typeface.DEFAULT
        textPaint.textSize = bigSize
        textPaint.color = if (spec.mutedLabel) t.muted else fg
        val lx = if (isFullWidthPunctuation(label)) {
            textPaint.getTextBounds(label, 0, label.length, bounds)
            r.centerX() - bounds.exactCenterX()
        } else {
            r.centerX() - labelW / 2f
        }
        canvas.drawText(label, lx, topY + hintH + gap - bigFm.ascent, textPaint)
    }

    private fun drawPastelBackspaceIcon(canvas: Canvas, r: RectF, color: Int) {
        val d = pastelBackspaceIcon ?: context.getDrawable(R.drawable.ic_pastel_backspace)!!.mutate().also {
            pastelBackspaceIcon = it
        }
        d.setTint(color)
        val s = dp(20f).toInt()
        val cx = r.centerX().toInt()
        val cy = r.centerY().toInt()
        d.setBounds(cx - s / 2, cy - s / 2, cx + s / 2, cy + s / 2)
        d.draw(canvas)
    }

    private fun drawPastelSymbolIcon(canvas: Canvas, r: RectF, color: Int) {
        val d = pastelSymbolIcon ?: context.getDrawable(R.drawable.ic_pastel_symbol)!!.mutate().also {
            pastelSymbolIcon = it
        }
        d.setTint(color)
        val s = dp(21f).toInt()
        val cx = r.centerX().toInt()
        val cy = r.centerY().toInt()
        d.setBounds(cx - s / 2, cy - s / 2, cx + s / 2, cy + s / 2)
        d.draw(canvas)
    }

    private fun drawHeader(canvas: Canvas, spec: KeySpec, r: RectF, inSideRail: Boolean = false) {
        val label = spec.label ?: return
        val t = theme
        textPaint.typeface = hintTypeface
        textPaint.textSize = ReadableTextMetrics.clampTextPx(dp(spec.labelDp), density)
        if (inSideRail) {
            val room = r.width() - dp(4f)
            val w = textPaint.measureText(label)
            if (w > room && w > 0f) {
                textPaint.textSize = ReadableTextMetrics.clampTextPx(textPaint.textSize * (room / w), density)
            }
            textPaint.color = t.preedit
            val fm = textPaint.fontMetrics
            val tw = textPaint.measureText(label)
            canvas.drawText(label, r.centerX() - tw / 2f, r.centerY() - (fm.ascent + fm.descent) / 2f, textPaint)
            return
        }
        val barW = dp(3f)
        val barH = dp(10f)
        fillPaint.color = t.pastel?.coralBg ?: t.accent
        tmp.set(r.left + dp(4f), r.centerY() - barH / 2f, r.left + dp(4f) + barW, r.centerY() + barH / 2f)
        canvas.drawRoundRect(tmp, barW / 2f, barW / 2f, fillPaint)
        textPaint.color = t.muted
        val fm = textPaint.fontMetrics
        canvas.drawText(label, r.left + dp(11f), r.centerY() - (fm.ascent + fm.descent) / 2f, textPaint)
    }

    /** 表情｜颜文字｜符号: one key face holding a pill per choice, the selected one filled. */
    private fun drawSegmented(canvas: Canvas, spec: KeySpec, r: RectF) {
        val t = theme
        val radius = dp(t.radiusDp)
        fillPaint.color = if (t.pastel != null) t.key else t.fn
        canvas.drawRoundRect(r, radius, radius, fillPaint)
        if (t.keyBorder != null) {
            val sw = dp(t.keyBorderWidthDp)
            strokePaint.color = t.keyBorder
            strokePaint.strokeWidth = sw
            tmp.set(r)
            tmp.inset(sw / 2f, sw / 2f)
            canvas.drawRoundRect(tmp, radius, radius, strokePaint)
        }
        val n = spec.segments.size
        if (n == 0) return
        val pad = dp(if (t.borderAllKeys) 3.5f else 3f)
        val segW = (r.width() - 2 * pad - pad * (n - 1)) / n
        val pill = min(dp(t.pillRadiusDp), max(dp(4f), radius - pad))
        textPaint.textSize = dp(spec.labelDp)
        for ((i, seg) in spec.segments.withIndex()) {
            val left = r.left + pad + i * (segW + pad)
            tmp.set(left, r.top + pad, left + segW, r.bottom - pad)
            val on = i == spec.selected
            if (on) {
                fillPaint.color = t.pillBg
                canvas.drawRoundRect(tmp, pill, pill, fillPaint)
                if (t.borderAllKeys && t.keyBorder != null) {
                    val sw = dp(1.2f)
                    strokePaint.color = t.keyBorder
                    strokePaint.strokeWidth = sw
                    tmp2.set(tmp)
                    tmp2.inset(sw / 2f, sw / 2f)
                    canvas.drawRoundRect(tmp2, pill, pill, strokePaint)
                }
            }
            textPaint.typeface = if (on) hintTypeface else Typeface.DEFAULT
            textPaint.color = if (on) t.pillText else t.text
            val fm = textPaint.fontMetrics
            val tw = textPaint.measureText(seg.label)
            canvas.drawText(seg.label, tmp.centerX() - tw / 2f, tmp.centerY() - (fm.ascent + fm.descent) / 2f, textPaint)
        }
    }

    private fun segmentAt(k: Key, x: Float): Segment? {
        val n = k.spec.segments.size
        if (n == 0) return null
        val r = visibleRect(k, tmp)
        val i = ((x - r.left) / (r.width() / n)).toInt().coerceIn(0, n - 1)
        return k.spec.segments[i]
    }

    private fun drawListItem(canvas: Canvas, spec: KeySpec, r: RectF, pressed: Boolean) {
        val t = theme
        val on = spec.kind == KeyKind.LIST_ON
        val isT9Rail = spec.action !is KeyAction.Block
        val inPastelRail = t.t9RailCardBg != null && isT9Rail
        if (spec.dividerBefore && isT9Rail) {
            fillPaint.color = t.sep
            canvas.drawRect(r.left + dp(8f), r.top - dp(1.5f), r.right - dp(8f), r.top - dp(0.5f), fillPaint)
        }
        val pill = dp(if (inPastelRail) 8f else t.pillRadiusDp)
        if (on || pressed) {
            fillPaint.color = when {
                on && inPastelRail && t.pastel != null -> t.pastel.skyBg
                on -> t.pillBg
                else -> t.pressed
            }
            canvas.drawRoundRect(r, pill, pill, fillPaint)
            if (on && inPastelRail && t.borderAllKeys && t.keyBorder != null) {
                val sw = dp(1.1f)
                strokePaint.color = t.keyBorder
                strokePaint.strokeWidth = sw
                tmp.set(r)
                tmp.inset(sw / 2f, sw / 2f)
                canvas.drawRoundRect(tmp, pill, pill, strokePaint)
            }
        } else if (spec.subtleHighlight && isT9Rail) {
            // Subtle non-solid outline for unlocked recommended T9 syllable (never confused with solid LIST_ON).
            val sw = dp(1f)
            strokePaint.color = t.sep
            strokePaint.strokeWidth = sw
            tmp.set(r)
            tmp.inset(dp(2f), dp(2f))
            canvas.drawRoundRect(tmp, pill, pill, strokePaint)
        }
        val label = spec.label ?: return
        textPaint.typeface = if ((on || spec.subtleHighlight) && isT9Rail) hintTypeface else Typeface.DEFAULT
        textPaint.textSize = ReadableTextMetrics.clampTextPx(dp(spec.labelDp), density)
        val room = r.width() - dp(if (isT9Rail) ColumnGridGeometry.T9_RAIL_TEXT_MARGIN_DP else 12f)
        val w = textPaint.measureText(label)
        if (w > room && w > 0f) {
            textPaint.textSize = ReadableTextMetrics.clampTextPx(textPaint.textSize * (room / w), density)
        }
        textPaint.color = when {
            on && inPastelRail && t.pastel != null -> t.pastel.skyFg
            on -> t.pillText
            spec.mutedLabel -> t.muted
            spec.subtleHighlight && isT9Rail -> t.preedit
            else -> t.text
        }
        val fm = textPaint.fontMetrics
        val baseline = r.centerY() - (fm.ascent + fm.descent) / 2f
        if (isT9Rail) {
            val x = if (isFullWidthPunctuation(label)) {
                textPaint.getTextBounds(label, 0, label.length, bounds)
                r.centerX() - bounds.exactCenterX()
            } else {
                r.centerX() - textPaint.measureText(label) / 2f
            }
            canvas.drawText(label, x, baseline, textPaint)
            val isT9SyllableAction = spec.action is KeyAction.T9LockSyllable ||
                spec.action is KeyAction.T9ConstrainSlot ||
                spec.action is KeyAction.T9ClearSlotConstraint ||
                spec.action == KeyAction.T9ResetRailToSlot0
            if (inPastelRail && !on && !isT9SyllableAction) {
                fillPaint.color = t.sep
                canvas.drawRect(r.left + dp(6f), r.bottom - dp(0.75f), r.right - dp(6f), r.bottom, fillPaint)
            }
        } else {
            canvas.drawText(label, r.left + dp(8f), baseline, textPaint)
        }
    }

    private fun drawLabel(canvas: Canvas, spec: KeySpec, r: RectF, fg: Int) {
        val label = spec.label ?: return
        val caption = spec.caption
        if (caption != null) {
            drawCaptionedLabel(canvas, spec, label, caption, r, fg)
            return
        }
        var small = ReadableTextMetrics.clampTextPx(dp(spec.subDp), density)
        var big = ReadableTextMetrics.clampTextPx(dp(spec.labelDp), density)
        // Landscape's shorter grid rows: an emoji sized for a 40 dp row would not fit a 30 dp one.
        val tallest = r.height() * 0.75f
        if (big > tallest) {
            small = ReadableTextMetrics.clampTextPx(small * (tallest / big), density)
            big = ReadableTextMetrics.clampTextPx(tallest, density)
        }
        textPaint.typeface = when {
            spec.kind == KeyKind.BARE -> EmojiFont.typeface
            spec.mono -> Typeface.MONOSPACE
            else -> Typeface.DEFAULT
        }
        textPaint.textSize = small
        var preW = spec.pre?.let { textPaint.measureText(it) } ?: 0f
        var subW = spec.sub?.let { textPaint.measureText(it) } ?: 0f
        textPaint.textSize = big
        var labelW = textPaint.measureText(label)
        // A long label on a narrow key (下一项 on the enter key, a long kaomoji) shrinks to fit
        // instead of running into the key's edges.
        val room = r.width() - dp(8f)
        val total = preW + labelW + subW
        if (total > room && total > 0f) {
            val scale = room / total
            small = ReadableTextMetrics.clampTextPx(small * scale, density)
            big = ReadableTextMetrics.clampTextPx(big * scale, density)
            textPaint.textSize = small
            preW = spec.pre?.let { textPaint.measureText(it) } ?: 0f
            subW = spec.sub?.let { textPaint.measureText(it) } ?: 0f
            textPaint.textSize = big
            labelW = textPaint.measureText(label)
        }
        val fm = textPaint.fontMetrics
        val baseline = r.centerY() - (fm.ascent + fm.descent) / 2f
        var x = r.centerX() - (preW + labelW + subW) / 2f
        if (spec.pre == null && spec.sub == null && isFullWidthPunctuation(label)) {
            // Full-width punctuation sits in one corner of its em box: centre the ink sideways,
            // but keep its height so ， and ’ still read differently.
            textPaint.getTextBounds(label, 0, label.length, bounds)
            x = r.centerX() - bounds.exactCenterX()
        }
        val mutedOnKey = if (theme.pastel != null && spec.tone != KeyTone.DEFAULT) {
            (fg and 0x00FFFFFF) or 0xA8000000.toInt()
        } else {
            theme.muted
        }
        spec.pre?.let {
            textPaint.textSize = small
            textPaint.color = mutedOnKey
            canvas.drawText(it, x, baseline, textPaint)
            x += preW
        }
        textPaint.textSize = big
        textPaint.color = if (spec.mutedLabel) mutedOnKey else fg
        canvas.drawText(label, x, baseline, textPaint)
        x += labelW
        spec.sub?.let {
            textPaint.textSize = small
            textPaint.color = mutedOnKey
            canvas.drawText(it, x, baseline, textPaint)
        }
    }

    private fun drawCaptionedLabel(
        canvas: Canvas,
        spec: KeySpec,
        label: String,
        caption: String,
        r: RectF,
        fg: Int,
    ) {
        val t = theme
        val pastel = t.pastel
        if (t.centeredTopHints && (spec.action is KeyAction.T9Digit || spec.action is KeyAction.T9One)) {
            val topText: String
            val mainText: String
            val topColor: Int
            val mainColor: Int
            if (spec.action is KeyAction.T9Digit) {
                topText = label
                mainText = caption
                topColor = t.muted
                mainColor = fg
            } else {
                topText = caption
                mainText = label
                val composing = caption == "'"
                topColor = if (composing) t.preedit else t.muted
                mainColor = if (composing && pastel != null) pastel.skyFg else fg
            }
            val topSize = ReadableTextMetrics.t9CenteredTopTextPx(r.height(), density)
            var mainSize = ReadableTextMetrics.clampTextPx(
                min(dp(if (mainText.length >= 4) 14f else 15.5f), r.height() * 0.36f),
                density,
            )
            textPaint.typeface = hintTypeface
            textPaint.textSize = mainSize
            var mainW = textPaint.measureText(mainText)
            val room = r.width() - dp(8f)
            if (mainW > room && mainW > 0f) {
                mainSize = ReadableTextMetrics.clampTextPx(mainSize * (room / mainW), density)
                textPaint.textSize = mainSize
                mainW = textPaint.measureText(mainText)
            }
            val mainFm = textPaint.fontMetrics
            val mainH = mainFm.descent - mainFm.ascent

            textPaint.typeface = Typeface.DEFAULT
            textPaint.textSize = topSize
            val topW = textPaint.measureText(topText)
            val topFm = textPaint.fontMetrics
            val topH = topFm.descent - topFm.ascent

            val gap = dp(2f)
            val topY = r.centerY() - (topH + gap + mainH) / 2f
            textPaint.color = topColor
            canvas.drawText(topText, r.centerX() - topW / 2f, topY - topFm.ascent, textPaint)

            textPaint.typeface = hintTypeface
            textPaint.textSize = mainSize
            textPaint.color = mainColor
            val mainX = if (isFullWidthPunctuation(mainText)) {
                textPaint.getTextBounds(mainText, 0, mainText.length, bounds)
                r.centerX() - bounds.exactCenterX()
            } else {
                r.centerX() - mainW / 2f
            }
            canvas.drawText(mainText, mainX, topY + topH + gap - mainFm.ascent, textPaint)
            return
        }
        var big = ReadableTextMetrics.clampTextPx(min(dp(spec.labelDp), r.height() * 0.46f), density)
        var cap = ReadableTextMetrics.classicCaptionTextPx(spec.captionDp, r.height(), density)
        textPaint.typeface = Typeface.DEFAULT
        textPaint.textSize = big
        var labelW = textPaint.measureText(label)
        textPaint.typeface = hintTypeface
        textPaint.textSize = cap
        var capW = textPaint.measureText(caption)
        val room = r.width() - dp(6f)
        val maxW = max(labelW, capW)
        if (maxW > room && maxW > 0f) {
            val scale = room / maxW
            big = ReadableTextMetrics.clampTextPx(big * scale, density)
            cap = ReadableTextMetrics.clampTextPx(cap * scale, density)
            textPaint.typeface = Typeface.DEFAULT
            textPaint.textSize = big
            labelW = textPaint.measureText(label)
            textPaint.typeface = hintTypeface
            textPaint.textSize = cap
            capW = textPaint.measureText(caption)
        }

        textPaint.typeface = Typeface.DEFAULT
        textPaint.textSize = big
        val bigFm = textPaint.fontMetrics
        val bigH = bigFm.descent - bigFm.ascent

        textPaint.typeface = hintTypeface
        textPaint.textSize = cap
        val capFm = textPaint.fontMetrics
        val capH = capFm.descent - capFm.ascent

        val gap = dp(1f)
        val topY = r.centerY() - (bigH + gap + capH) / 2f

        textPaint.typeface = Typeface.DEFAULT
        textPaint.textSize = big
        textPaint.color = if (spec.mutedLabel) theme.muted else fg
        val lx = if (isFullWidthPunctuation(label)) {
            textPaint.getTextBounds(label, 0, label.length, bounds)
            r.centerX() - bounds.exactCenterX()
        } else {
            r.centerX() - labelW / 2f
        }
        canvas.drawText(label, lx, topY - bigFm.ascent, textPaint)

        textPaint.typeface = hintTypeface
        textPaint.textSize = cap
        textPaint.color = theme.muted
        canvas.drawText(caption, r.centerX() - capW / 2f, topY + bigH + gap - capFm.ascent, textPaint)
    }

    private fun drawIcon(canvas: Canvas, icon: KeyIcon, r: RectF, color: Int, sizeDp: Float = 22f) {
        val d = icons.getOrPut(icon) { context.getDrawable(iconRes(icon))!!.mutate() }
        d.setTint(color)
        val s = dp(sizeDp).toInt()
        val cx = r.centerX().toInt()
        val cy = r.centerY().toInt()
        d.setBounds(cx - s / 2, cy - s / 2, cx + s / 2, cy + s / 2)
        d.draw(canvas)
    }

    private fun iconRes(icon: KeyIcon): Int = when (icon) {
        KeyIcon.BACKSPACE -> R.drawable.ic_backspace
        KeyIcon.SHIFT -> R.drawable.ic_shift
        KeyIcon.SHIFT_ON -> R.drawable.ic_shift_on
        KeyIcon.SHIFT_LOCK -> R.drawable.ic_shift_lock
        KeyIcon.SPACE -> R.drawable.ic_space
        KeyIcon.ENTER -> R.drawable.ic_enter
        KeyIcon.LEFT -> R.drawable.ic_chevron_left
        KeyIcon.RIGHT -> R.drawable.ic_chevron_right
        KeyIcon.UP -> R.drawable.ic_chevron_up
        KeyIcon.DOWN -> R.drawable.ic_chevron_down
    }

    // ---------------------------------------------------------------- touch

    @SuppressLint("ClickableViewAccessibility")
    override fun onTouchEvent(ev: MotionEvent): Boolean {
        val tracker = velocity ?: VelocityTracker.obtain().also { velocity = it }
        tracker.addMovement(ev)
        when (ev.actionMasked) {
            MotionEvent.ACTION_DOWN, MotionEvent.ACTION_POINTER_DOWN -> {
                touch?.let { finish(it, commit = true) }
                val i = ev.actionIndex
                val x = ev.getX(i)
                val y = ev.getY(i)
                // Only absorb the tap when touching the pane that is actually flinging;
                // tapping a main keypad key while the side rail is coasting must not swallow the key.
                val stoppedFling = !scroller.isFinished && paneAt(x, y) == flingPane
                scroller.forceFinished(true)
                start(ev.getPointerId(i), x, y, stoppedFling)
            }
            MotionEvent.ACTION_MOVE -> {
                val t = touch ?: return true
                val i = ev.findPointerIndex(t.pointerId)
                if (i >= 0) move(t, ev.getX(i), ev.getY(i))
            }
            MotionEvent.ACTION_UP, MotionEvent.ACTION_POINTER_UP -> {
                val t = touch
                if (t != null && ev.getPointerId(ev.actionIndex) == t.pointerId) {
                    finish(t, commit = true)
                } else if (ev.actionMasked == MotionEvent.ACTION_UP) {
                    mainHandler.removeCallbacks(longPressRunnable)
                    mainHandler.removeCallbacks(repeatRunnable)
                }
                if (ev.actionMasked == MotionEvent.ACTION_UP) recycleVelocity()
            }
            MotionEvent.ACTION_CANCEL -> {
                val t = touch
                if (t != null) {
                    finish(t, commit = false)
                } else {
                    cancelTouch()
                }
                recycleVelocity()
            }
        }
        return true
    }

    private fun recycleVelocity() {
        velocity?.recycle()
        velocity = null
    }

    private fun start(pointerId: Int, x: Float, y: Float, stoppedFling: Boolean) {
        val key = if (stoppedFling) null else keyAt(x, y)
        val t = Touch(pointerId, key, paneAt(x, y), x, y)
        touch = t
        if (key == null) return
        press(key)
        if (key.spec.action == KeyAction.Backspace) {
            dispatchBackspaceEvent(listener, isRepeat = false)
            repeatCount = 0
            if (touch === t && t.mode == Mode.PRESS && t.key?.spec?.action == KeyAction.Backspace) {
                mainHandler.postDelayed(repeatRunnable, 400L)
            }
        }
        if (touch === t) {
            t.key?.let { scheduleLongPress(it) }
        }
    }

    private fun scheduleLongPress(key: Key) {
        mainHandler.removeCallbacks(longPressRunnable)
        if (key.spec.longPress.isNotEmpty() || key.spec.hint != null || key.spec.menu) {
            mainHandler.postDelayed(longPressRunnable, 380L)
        }
    }

    private fun press(key: Key) {
        pressedKey = key
        if (listener.hapticsEnabled()) performHapticFeedback(HapticFeedbackConstants.KEYBOARD_TAP)
        if (listener.soundEnabled()) playSoundEffect(SoundEffectConstants.CLICK)
        showKeyPreview(key, pressPreviewText(key.spec))
        invalidate()
    }

    private fun showKeyPreview(key: Key, label: String?) {
        if ((key.spec.kind == KeyKind.CHAR || key.spec.kind == KeyKind.BARE) && label != null) {
            overlay?.showPreview(toOverlay(key), label, key.spec.mono, emoji = key.spec.kind == KeyKind.BARE)
        } else {
            overlay?.hidePreview()
        }
    }

    private fun clearPressVisuals() {
        mainHandler.removeCallbacks(longPressRunnable)
        pressedKey = null
        overlay?.hidePreview()
        invalidate()
    }

    private fun move(t: Touch, x: Float, y: Float) {
        val key = t.key
        val dx = x - t.downX
        val dy = y - t.downY
        when (t.mode) {
            Mode.LONG -> overlay?.selectAt(toOverlayX(x))
            Mode.MENU -> overlay?.selectMenuAt(toOverlayX(x), toOverlayY(y))
            Mode.SCROLL -> setScroll(t.pane, scroll[t.pane] - (y - t.lastY), byUser = true)
            Mode.SPACE_SWIPE -> {
                val step = dp(14f)
                while (x - t.stepAnchorX >= step) {
                    listener.onCursorStep(1)
                    t.stepAnchorX += step
                }
                while (t.stepAnchorX - x >= step) {
                    listener.onCursorStep(-1)
                    t.stepAnchorX -= step
                }
            }
            Mode.BACK_CLEAR -> Unit
            Mode.FLICK_UP -> {
                if (key != null && T9FlickGesture.shouldCancelFlick(dy, density, compact)) {
                    t.mode = Mode.PRESS
                    // Do not reschedule longPressRunnable so pulling back cannot unexpectedly pop choices.
                    showKeyPreview(key, pressPreviewText(key.spec))
                    invalidate()
                }
            }
            Mode.PRESS -> when {
                t.pane >= 0 && (key == null || key.pane >= 0) && abs(dy) > touchSlop && maxScroll(t.pane) > 0f -> {
                    t.mode = Mode.SCROLL
                    clearPressVisuals()
                }
                key == null -> Unit
                key.spec.action == KeyAction.Space && abs(dx) > touchSlop -> {
                    t.mode = Mode.SPACE_SWIPE
                    t.stepAnchorX = x
                    clearPressVisuals()
                }
                key.spec.action == KeyAction.Backspace -> {
                    if (dx < -dp(48f)) {
                        t.mode = Mode.BACK_CLEAR
                        mainHandler.removeCallbacks(repeatRunnable)
                    }
                }
                key.spec.flickUp != null && T9FlickGesture.shouldTriggerFlick(dx, dy, touchSlop, density, compact) -> {
                    t.mode = Mode.FLICK_UP
                    mainHandler.removeCallbacks(longPressRunnable)
                    if (listener.hapticsEnabled()) performHapticFeedback(HapticFeedbackConstants.CLOCK_TICK)
                    showKeyPreview(key, key.spec.flickUp)
                    invalidate()
                }
                key.spec.flickUp != null && T9FlickGesture.inUpwardCone(dx, dy, touchSlop) -> {
                    // Suspend neighbour slide while traveling upward toward the flick-up threshold.
                    Unit
                }
                (key.pane == FIXED || (key.pane == MAIN && maxScroll(MAIN) <= 0f)) &&
                    T9FlickGesture.canSlideFrom(key.spec.action, key.spec.kind) -> {
                    // Sliding onto a neighbouring key types that one instead.
                    val other = keyAt(x, y)
                    if (other != null && other !== key &&
                        (other.pane == FIXED || (other.pane == MAIN && maxScroll(MAIN) <= 0f)) &&
                        T9FlickGesture.canSlideInto(other.spec.action, other.spec.kind)
                    ) {
                        t.key = other
                        press(other)
                        scheduleLongPress(other)
                    }
                }
                else -> Unit
            }
        }
        t.lastX = x
        t.lastY = y
    }

    private fun onLongPress() {
        val t = touch ?: return
        val key = t.key ?: return
        if (t.mode != Mode.PRESS) return
        val options = key.spec.longPress.ifEmpty { listOfNotNull(key.spec.hint) }
        if (options.isNotEmpty()) {
            t.mode = Mode.LONG
            overlay?.hidePreview()
            overlay?.showOptions(toOverlay(key), options, key.spec.longPressSelected, emoji = key.spec.kind == KeyKind.BARE)
        } else if (key.spec.menu) {
            val menu = listener.keyMenu(key.spec.action) ?: return
            t.mode = Mode.MENU
            overlay?.hidePreview()
            overlay?.showMenu(toOverlay(key), menu)
        } else {
            return
        }
        if (listener.hapticsEnabled()) performHapticFeedback(HapticFeedbackConstants.LONG_PRESS)
    }

    private fun finish(t: Touch, commit: Boolean) {
        mainHandler.removeCallbacks(longPressRunnable)
        mainHandler.removeCallbacks(repeatRunnable)
        touch = null
        val key = t.key
        pressedKey = null
        invalidate()
        when (t.mode) {
            Mode.MENU -> {
                val ov = overlay ?: return
                val action = key?.spec?.action
                val picked = ov.selectedMenuItem()
                if (!commit || action == null) {
                    ov.hideAll()
                } else if (picked >= 0) {
                    ov.hideAll()
                    listener.onKeyMenuPicked(action, picked)
                } else {
                    // Let go without sliding onto an item: the menu stays up for a tap.
                    ov.pinMenu { listener.onKeyMenuPicked(action, it) }
                }
                return
            }
            Mode.SCROLL -> {
                overlay?.hideAll()
                if (commit) fling(t)
                return
            }
            else -> Unit
        }
        val chosen = if (t.mode == Mode.LONG) overlay?.selectedOption() else null
        overlay?.hideAll()
        if (!commit) return
        when (t.mode) {
            Mode.PRESS -> if (key != null && key.spec.action != KeyAction.Backspace) {
                if (key.spec.segments.isNotEmpty()) {
                    segmentAt(key, t.lastX)?.let { listener.onKey(it.action) }
                } else {
                    listener.onKey(key.spec.action)
                }
            }
            Mode.LONG -> if (chosen != null && key != null) listener.onKeyText(chosen, key.spec.action)
            Mode.FLICK_UP -> {
                val flick = key?.spec?.flickUp
                if (flick != null) listener.onKeyText(flick, key.spec.action)
            }
            Mode.BACK_CLEAR -> listener.onClearComposition()
            else -> Unit
        }
    }

    fun cancelTouch() {
        mainHandler.removeCallbacks(longPressRunnable)
        mainHandler.removeCallbacks(repeatRunnable)
        touch = null
        pressedKey = null
        overlay?.hideAll()
    }

    override fun onDetachedFromWindow() {
        cancelTouch()
        scroller.forceFinished(true)
        recycleVelocity()
        super.onDetachedFromWindow()
    }

    // ---------------------------------------------------------------- overlay coordinates

    private val selfLoc = IntArray(2)
    private val overlayLoc = IntArray(2)

    private fun overlayOffset(): kotlin.Pair<Float, Float> {
        val ov = overlay ?: return 0f to 0f
        getLocationInWindow(selfLoc)
        ov.getLocationInWindow(overlayLoc)
        return (selfLoc[0] - overlayLoc[0]).toFloat() to (selfLoc[1] - overlayLoc[1]).toFloat()
    }

    private fun toOverlay(k: Key): RectF {
        val r = RectF(visibleRect(k, RectF()))
        val (ox, oy) = overlayOffset()
        r.offset(ox, oy)
        return r
    }

    private fun toOverlayX(x: Float): Float = x + overlayOffset().first

    private fun toOverlayY(y: Float): Float = y + overlayOffset().second

    companion object {
        private const val FIXED = -1
        private const val MAIN = 0
        private const val SIDE = 1

        /**
         * Routes initial Backspace press (`isRepeat = false`) to [Listener.onKey] and held repeat
         * ticks (`isRepeat = true`) to [Listener.onBackspaceRepeat].
         */
        internal fun dispatchBackspaceEvent(listener: Listener, isRepeat: Boolean) {
            if (isRepeat) {
                listener.onBackspaceRepeat()
            } else {
                listener.onKey(KeyAction.Backspace)
            }
        }
    }
}
