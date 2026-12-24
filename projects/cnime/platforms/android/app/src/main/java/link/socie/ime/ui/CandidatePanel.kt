package link.socie.ime.ui

import android.annotation.SuppressLint
import android.content.Context
import android.content.res.ColorStateList
import android.graphics.Canvas
import android.graphics.Color
import android.graphics.Paint
import android.graphics.RectF
import android.graphics.Typeface
import android.graphics.drawable.GradientDrawable
import android.graphics.drawable.RippleDrawable
import android.os.Handler
import android.os.Looper
import android.util.TypedValue
import android.view.Gravity
import android.view.HapticFeedbackConstants
import android.view.MotionEvent
import android.view.View
import android.view.ViewConfiguration
import android.widget.ImageView
import android.widget.LinearLayout
import android.widget.ScrollView
import android.widget.TextView
import link.socie.ime.R
import kotlin.math.abs
import kotlin.math.ceil
import kotlin.math.max

/**
 * Expanded candidates: a scrolling 4-column grid plus collapse / 重输 / delete on the right.
 * With 注音 on, each candidate carries its tone-marked pinyin underneath; a long press opens a
 * menu to type the candidate, its pinyin or its zhuyin instead.
 */
@SuppressLint("ViewConstructor")
class CandidatePanel(context: Context, private val listener: Listener) : LinearLayout(context) {

    interface Listener {
        fun onCandidatePicked(index: Int)
        fun onCollapseCandidates()
        fun onResetComposition()
        fun onPanelBackspace()
        /** What a long press on candidate [index] offers, or null for nothing. */
        fun candidateMenu(index: Int): PopupOverlay.Menu?
        fun onCandidateMenuPicked(index: Int, item: Int)
        fun hapticsEnabled(): Boolean
        /** Fired after a touch, scroll/fling, or long-press menu completes inside the expanded panel. */
        fun onPanelInteractionEnded() {}
    }

    private val density = resources.displayMetrics.density
    private fun dp(v: Float) = v * density
    private fun dpi(v: Float) = (v * density + 0.5f).toInt()

    /** Where the long-press menu is drawn (named so the grid's own View.getOverlay() cannot shadow it). */
    var popups: PopupOverlay? = null
        set(value) {
            field?.onMenuDismissed = null
            field = value
            value?.onMenuDismissed = { notifyInteractionMaybeEnded() }
        }

    private var theme: KeyboardTheme = Skins.of(Skins.COSMIC, false)
    private val scroll = TrackingScrollView(context)
    private val grid = Grid(context)
    private val side = LinearLayout(context)
    private val collapse = ImageView(context)
    private val reset = TextView(context)
    private val backspace = ImageView(context)

    /**
     * True while the user is pressing, dragging, scrolling/flinging, or holding an open long-press
     * menu in the expanded candidate panel. Async PC reranks must defer updates until this is false.
     */
    val isInteracting: Boolean
        get() = scroll.isTouchOrFlingActive || grid.isTouching || grid.hasActiveMenu || (popups?.hasOpenMenu == true)

    private fun notifyInteractionMaybeEnded() {
        if (!isInteracting) {
            listener.onPanelInteractionEnded()
        }
    }

    init {
        orientation = HORIZONTAL
        scroll.isVerticalScrollBarEnabled = false
        scroll.overScrollMode = OVER_SCROLL_NEVER
        scroll.addView(grid, LayoutParams(LayoutParams.MATCH_PARENT, LayoutParams.WRAP_CONTENT))
        addView(scroll, LayoutParams(0, LayoutParams.MATCH_PARENT, 1f))

        side.orientation = VERTICAL
        side.setPadding(dpi(6f), dpi(6f), dpi(6f), dpi(6f))
        collapse.scaleType = ImageView.ScaleType.CENTER
        collapse.contentDescription = "收起候选"
        collapse.setOnClickListener { listener.onCollapseCandidates() }
        reset.text = "重输"
        reset.gravity = Gravity.CENTER
        reset.setTextSize(TypedValue.COMPLEX_UNIT_DIP, 15f)
        reset.setOnClickListener { listener.onResetComposition() }
        backspace.scaleType = ImageView.ScaleType.CENTER
        backspace.contentDescription = "删除"
        backspace.setOnClickListener { listener.onPanelBackspace() }
        side.addView(collapse, LayoutParams(LayoutParams.MATCH_PARENT, 0, 1f))
        side.addView(reset, LayoutParams(LayoutParams.MATCH_PARENT, 0, 1f).apply { topMargin = dpi(8f) })
        side.addView(backspace, LayoutParams(LayoutParams.MATCH_PARENT, 0, 1f).apply { topMargin = dpi(8f) })
        addView(side, LayoutParams(dpi(64f), LayoutParams.MATCH_PARENT))
    }

    fun applyTheme(t: KeyboardTheme) {
        theme = t
        setBackgroundColor(t.board)
        val pastel = t.pastel
        collapse.background = rippleKeyBackground(t, if (pastel != null) t.key else t.fn, KeyCorner.TOP_RIGHT)
        reset.background = rippleKeyBackground(t, pastel?.skyBg ?: t.fn, KeyCorner.NORMAL)
        backspace.background = rippleKeyBackground(t, pastel?.apricotBg ?: t.fn, KeyCorner.BOTTOM_RIGHT)
        collapse.setImageDrawable(context.getDrawable(R.drawable.ic_chevron_up)!!.mutate().apply { setTint(t.text) })
        val bkRes = if (pastel != null) R.drawable.ic_pastel_backspace else R.drawable.ic_backspace
        backspace.setImageDrawable(context.getDrawable(bkRes)!!.mutate().apply { setTint(pastel?.apricotFg ?: t.text) })
        reset.setTextColor(pastel?.skyFg ?: t.text)
        grid.invalidate()
    }

    /**
     * [ruby]: tone-marked pinyin per candidate (null where there is none), or null with 注音 off.
     * [resetScroll]: false for async PC rerank updates so active touch/menu/scroll are never disrupted.
     */
    fun setCandidates(items: List<TopBar.Candidate>, ruby: List<String?>?, resetScroll: Boolean = true) {
        val sameItems = items == grid.items
        if (resetScroll && !sameItems) {
            scroll.resetInteractionState()
            grid.cancelTouch()
            popups?.hideAll()
        }
        grid.ruby = ruby
        grid.items = items
        if (resetScroll && !sameItems) scroll.scrollToTopProgrammatically()
    }

    fun cancelTouch() {
        scroll.resetInteractionState()
        grid.cancelTouch()
        notifyInteractionMaybeEnded()
    }

    /** Landscape: shorter rows, and as many columns as the width holds (4 to 10) instead of 4. */
    var compact: Boolean = false
        set(value) {
            if (value == field) return
            field = value
            val pad = dpi(if (value) 6f else 8f)
            side.setPadding(dpi(6f), pad, dpi(4f), pad)
            grid.requestLayout()
            grid.invalidate()
        }

    private fun keyBackground(t: KeyboardTheme, fill: Int = t.fn, corner: KeyCorner = KeyCorner.NORMAL) = GradientDrawable().apply {
        setColor(fill)
        val baseR = dp(t.radiusDp)
        val boost = t.cornerBoostRadiusDp?.let { dp(it) }
        if (boost != null && corner != KeyCorner.NORMAL) {
            val radii = FloatArray(8) { baseR }
            when (corner) {
                KeyCorner.TOP_LEFT -> { radii[0] = boost; radii[1] = boost }
                KeyCorner.TOP_RIGHT -> { radii[2] = boost; radii[3] = boost }
                KeyCorner.BOTTOM_RIGHT -> { radii[4] = boost; radii[5] = boost }
                KeyCorner.BOTTOM_LEFT -> { radii[6] = boost; radii[7] = boost }
                KeyCorner.NORMAL -> Unit
            }
            cornerRadii = radii
        } else {
            cornerRadius = baseR
        }
        t.keyBorder?.let { setStroke(dpi(t.keyBorderWidthDp), it) }
    }

    private fun rippleKeyBackground(t: KeyboardTheme, fill: Int, corner: KeyCorner): RippleDrawable {
        val content = keyBackground(t, fill, corner)
        val mask = keyBackground(t, Color.WHITE, corner)
        val rippleColor = if (t.dark) 0x26FFFFFF else 0x1A18181B
        return RippleDrawable(ColorStateList.valueOf(rippleColor), content, mask)
    }

    private inner class TrackingScrollView(context: Context) : ScrollView(context) {
        private val scrollHandler = Handler(Looper.getMainLooper())
        private var touching = false
        private var flinging = false
        private var programmaticScroll = false
        private val flingSettleRunnable = Runnable {
            if (flinging) {
                flinging = false
                notifyInteractionMaybeEnded()
            }
        }

        val isTouchOrFlingActive: Boolean
            get() = touching || flinging

        fun resetInteractionState() {
            scrollHandler.removeCallbacks(flingSettleRunnable)
            touching = false
            flinging = false
        }

        fun scrollToTopProgrammatically() {
            programmaticScroll = true
            try {
                scrollTo(0, 0)
            } finally {
                programmaticScroll = false
            }
        }

        override fun dispatchTouchEvent(ev: MotionEvent): Boolean {
            // Track touch lifecycle in dispatchTouchEvent rather than onInterceptTouchEvent so
            // child calls to requestDisallowInterceptTouchEvent(true) (e.g. Grid.openMenu) can
            // never swallow ACTION_UP/ACTION_CANCEL and strand `touching = true`.
            val action = ev.actionMasked
            if (action == MotionEvent.ACTION_DOWN) {
                touching = true
                scrollHandler.removeCallbacks(flingSettleRunnable)
            }
            return try {
                super.dispatchTouchEvent(ev)
            } finally {
                if (action == MotionEvent.ACTION_UP || action == MotionEvent.ACTION_CANCEL) {
                    touching = false
                    if (!flinging) {
                        notifyInteractionMaybeEnded()
                    }
                }
            }
        }

        override fun onScrollChanged(l: Int, t: Int, oldl: Int, oldt: Int) {
            super.onScrollChanged(l, t, oldl, oldt)
            if (!programmaticScroll && t != oldt) {
                flinging = true
                scrollHandler.removeCallbacks(flingSettleRunnable)
                scrollHandler.postDelayed(flingSettleRunnable, 180L)
            }
        }

        override fun onDetachedFromWindow() {
            resetInteractionState()
            super.onDetachedFromWindow()
        }
    }

    private inner class Grid(context: Context) : View(context) {
        private var cols = 4
        private val rowH get() = dp(if (compact) 44f else 52f)
        private val paint = Paint(Paint.ANTI_ALIAS_FLAG)
        private val textPaint = Paint(Paint.ANTI_ALIAS_FLAG).apply { textAlign = Paint.Align.CENTER }
        private val rubyPaint = Paint(Paint.ANTI_ALIAS_FLAG).apply { textAlign = Paint.Align.CENTER }
        private val cells = ArrayList<kotlin.Pair<Int, RectF>>()
        private val slop = ViewConfiguration.get(context).scaledTouchSlop
        private val mainHandler = Handler(Looper.getMainLooper())
        private var downX = 0f
        private var downY = 0f
        private var downIndex = -1
        private var pressedIndex = -1
        private var menuIndex = -1
        private var fingerDown = false
        private val longPress = Runnable { openMenu() }

        val isTouching: Boolean
            get() = fingerDown

        val hasActiveMenu: Boolean
            get() = menuIndex >= 0

        var ruby: List<String?>? = null

        var items: List<TopBar.Candidate> = emptyList()
            set(value) {
                field = value
                requestLayout()
                invalidate()
            }

        private fun rubyOf(i: Int): String? = ruby?.getOrNull(i)

        private fun faceOf(c: TopBar.Candidate): Typeface = if (c.emoji) EmojiFont.typeface else Typeface.DEFAULT

        private fun pack(width: Float): Float {
            cells.clear()
            if (width <= 0f) return 0f
            cols = if (compact) (width / dp(92f)).toInt().coerceIn(4, 10) else 4
            val cellW = width / cols
            textPaint.textSize = dp(19f)
            rubyPaint.textSize = dp(11f)
            var col = 0
            var row = 0
            for ((i, c) in items.withIndex()) {
                textPaint.typeface = faceOf(c)
                val displayText = if (c.fromPc) c.text + "⁺" else c.text
                val textW = textPaint.measureText(displayText)
                val rubyW = rubyOf(i)?.let { rubyPaint.measureText(it) } ?: 0f
                val need = max(textW, rubyW) + dp(28f)
                val span = ceil(need / cellW).toInt().coerceIn(1, cols)
                if (col + span > cols) {
                    col = 0
                    row++
                }
                cells += i to RectF(col * cellW, row * rowH, (col + span) * cellW, (row + 1) * rowH)
                col += span
            }
            return if (items.isEmpty()) 0f else (row + 1) * rowH
        }

        override fun onMeasure(widthMeasureSpec: Int, heightMeasureSpec: Int) {
            val w = MeasureSpec.getSize(widthMeasureSpec)
            val h = pack(w.toFloat())
            setMeasuredDimension(w, h.toInt())
        }

        override fun onSizeChanged(w: Int, h: Int, oldw: Int, oldh: Int) {
            pack(w.toFloat())
        }

        override fun onDraw(canvas: Canvas) {
            canvas.drawColor(theme.board)
            textPaint.textSize = dp(19f)
            rubyPaint.textSize = dp(11f)
            rubyPaint.color = theme.preedit
            val fm = textPaint.fontMetrics
            val rfm = rubyPaint.fontMetrics
            val pillR = dp(theme.pillRadiusDp)
            for ((i, r) in cells) {
                if (i == pressedIndex || i == menuIndex) {
                    paint.color = theme.pressed
                    canvas.drawRect(r, paint)
                }
                paint.color = theme.sep
                canvas.drawRect(r.right - dp(1f), r.top, r.right, r.bottom, paint)
                canvas.drawRect(r.left, r.bottom - dp(1f), r.right, r.bottom, paint)
                val c = items[i]
                textPaint.typeface = faceOf(c)
                val text = if (c.fromPc) c.text + "⁺" else c.text
                val rubyText = rubyOf(i)
                // With pinyin underneath, the word moves up to make room.
                val textCy = if (rubyText != null) r.centerY() - dp(7f) else r.centerY()
                val baseline = textCy - (fm.ascent + fm.descent) / 2f
                if (i == 0) {
                    val tw = textPaint.measureText(text)
                    val half = if (rubyText != null) dp(14f) else dp(15f)
                    val pillRect = RectF(
                        r.centerX() - tw / 2f - dp(10f),
                        textCy - half,
                        r.centerX() + tw / 2f + dp(10f),
                        textCy + half,
                    )
                    paint.style = Paint.Style.FILL
                    paint.color = theme.pillBg
                    canvas.drawRoundRect(pillRect, pillR, pillR, paint)
                    if (theme.borderAllKeys && theme.keyBorder != null) {
                        paint.style = Paint.Style.STROKE
                        paint.strokeWidth = dp(1.2f)
                        paint.color = theme.keyBorder!!
                        canvas.drawRoundRect(pillRect, pillR, pillR, paint)
                        paint.style = Paint.Style.FILL
                    }
                    textPaint.color = theme.pillText
                } else {
                    textPaint.color = if (c.isTailCompletion) theme.muted else theme.text
                }
                canvas.drawText(text, r.centerX(), baseline, textPaint)
                if (rubyText != null) {
                    canvas.drawText(rubyText, r.centerX(), r.centerY() + dp(15f) - (rfm.ascent + rfm.descent) / 2f, rubyPaint)
                }
            }
        }

        private fun indexAt(x: Float, y: Float): Int = cells.firstOrNull { it.second.contains(x, y) }?.first ?: -1

        private fun openMenu() {
            val i = downIndex
            if (i < 0) return
            val ov = popups ?: return
            val menu = listener.candidateMenu(i) ?: return
            val r = cells.firstOrNull { it.first == i }?.second ?: return
            // Keep the scroll view from taking the finger while it slides over the menu.
            parent?.requestDisallowInterceptTouchEvent(true)
            menuIndex = i
            pressedIndex = -1
            val (ox, oy) = ov.offsetOf(this)
            ov.showMenu(RectF(r).apply { offset(ox, oy) }, menu)
            if (listener.hapticsEnabled()) performHapticFeedback(HapticFeedbackConstants.LONG_PRESS)
            invalidate()
        }

        fun cancelTouch() {
            mainHandler.removeCallbacks(longPress)
            if (menuIndex >= 0) popups?.hideAll()
            fingerDown = false
            downIndex = -1
            pressedIndex = -1
            menuIndex = -1
            invalidate()
        }

        override fun onDetachedFromWindow() {
            cancelTouch()
            super.onDetachedFromWindow()
        }

        @SuppressLint("ClickableViewAccessibility")
        override fun onTouchEvent(ev: MotionEvent): Boolean {
            when (ev.actionMasked) {
                MotionEvent.ACTION_DOWN -> {
                    fingerDown = true
                    downX = ev.x
                    downY = ev.y
                    downIndex = indexAt(ev.x, ev.y)
                    pressedIndex = downIndex
                    menuIndex = -1
                    mainHandler.removeCallbacks(longPress)
                    if (downIndex >= 0) mainHandler.postDelayed(longPress, 380L)
                    invalidate()
                }
                MotionEvent.ACTION_MOVE -> {
                    val ov = popups
                    if (menuIndex >= 0 && ov != null) {
                        val (ox, oy) = ov.offsetOf(this)
                        ov.selectMenuAt(ev.x + ox, ev.y + oy)
                    } else if (abs(ev.x - downX) >= slop || abs(ev.y - downY) >= slop) {
                        mainHandler.removeCallbacks(longPress)
                        if (pressedIndex >= 0) {
                            pressedIndex = -1
                            invalidate()
                        }
                    }
                }
                MotionEvent.ACTION_UP -> {
                    fingerDown = false
                    mainHandler.removeCallbacks(longPress)
                    val ov = popups
                    val menuFor = menuIndex
                    pressedIndex = -1
                    menuIndex = -1
                    invalidate()
                    if (menuFor >= 0 && ov != null) {
                        val picked = ov.selectedMenuItem()
                        if (picked >= 0) {
                            ov.hideAll()
                            listener.onCandidateMenuPicked(menuFor, picked)
                        } else {
                            // Let go without sliding onto an item: the menu stays up for a tap.
                            ov.pinMenu { listener.onCandidateMenuPicked(menuFor, it) }
                        }
                    } else if (abs(ev.x - downX) < slop && abs(ev.y - downY) < slop) {
                        indexAt(ev.x, ev.y).takeIf { it >= 0 }?.let { listener.onCandidatePicked(it) }
                    }
                    notifyInteractionMaybeEnded()
                }
                MotionEvent.ACTION_CANCEL -> {
                    fingerDown = false
                    mainHandler.removeCallbacks(longPress)
                    if (menuIndex >= 0) popups?.hideAll()
                    pressedIndex = -1
                    menuIndex = -1
                    invalidate()
                    notifyInteractionMaybeEnded()
                }
            }
            return true
        }
    }
}
