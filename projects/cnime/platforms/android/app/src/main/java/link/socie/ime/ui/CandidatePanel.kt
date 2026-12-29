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
import android.widget.FrameLayout
import android.widget.HorizontalScrollView
import android.widget.ImageView
import android.widget.LinearLayout
import android.widget.ScrollView
import android.widget.TextView
import link.socie.ime.R
import kotlin.math.abs
import kotlin.math.ceil
import kotlin.math.max

/**
 * Expanded candidates panel:
 * - Standard 26-key / emoji-search mode: dynamic cross-column candidate grid + right action rail
 *   (collapse / 重输 / delete).
 * - T9 3-pane mode: independent left syllable/single-char rail (`第k音` / `筛选` + `单字` / `←整句`),
 *   center dynamic `span = 1..cols` grid with inline lossless soft-fold drawer
 *   (`"已折叠低置信词 (N) ▾"`) and independent multi-char prefix strip (`"前缀"`), plus right action rail.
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
        /** T9 expanded left rail: selects `[startDigit, endDigit) = syllable` constraint. */
        fun onExpandedT9SelectOption(startDigit: Int, endDigit: Int, syllable: String) {}
        /** T9 expanded left rail: clears constraint overlapping `[startDigit, endDigit)`. */
        fun onExpandedT9ClearSlotConstraint(startDigit: Int, endDigit: Int) {}
        /** T9 expanded left rail: switches between sentence view (`false`) and single-char view (`true`). */
        fun onExpandedT9ToggleSingleCharTab(enabled: Boolean) {}
        /** T9 expanded left rail (single-char tab): filters single chars by pinyin (`null` = all). */
        fun onExpandedT9SelectSingleCharPinyin(pinyin: String?) {}
    }

    data class T9ExpandedState(
        val slotStartDigit: Int,
        val slotEndDigit: Int,
        val slotOrdinal: Int,
        val slotOptions: List<Layouts.T9CollapsedSlotOption>,
        val activeSlotSyllable: String?,
        val leadSlotSyllable: String?,
        val singleCharTab: Boolean,
        val selectedSingleCharPinyin: String?,
        val partitions: ExpandedT9Partitions,
    )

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
    private var t9State: T9ExpandedState? = null
    private var lastRenderedRailKey: Any? = null
    private var lastRenderedPrefixes: List<ExpandedT9CandidateInput> = emptyList()
    private var lastRenderedPrefixTheme: KeyboardTheme? = null

    // Left T9 independent rail
    private val leftRail = LinearLayout(context)
    private val railHeader = TextView(context)
    private val railScroll = TrackingScrollView(context)
    private val railList = LinearLayout(context)
    private val railDivider = View(context)
    private val railTabBtn = TextView(context)

    // Center column: candidate grid + optional bottom prefix strip
    private val centerCol = LinearLayout(context)
    private val scroll = TrackingScrollView(context)
    private val grid = Grid(context)
    private val prefixDivider = View(context)
    private val prefixBar = LinearLayout(context)
    private val prefixLabel = TextView(context)
    private val prefixScroll = TrackingHorizontalScrollView(context)
    private val prefixRow = LinearLayout(context)

    // Right action column
    private val side = LinearLayout(context)
    private val collapse = ImageView(context)
    private val reset = TextView(context)
    private val backspace = ImageView(context)

    /**
     * True while the user is pressing, dragging, scrolling/flinging in ANY sub-pane (left rail,
     * candidate grid, or prefix bar), or holding an open long-press menu. Async PC reranks defer
     * updates until this becomes false.
     */
    val isInteracting: Boolean
        get() = scroll.isTouchOrFlingActive ||
            railScroll.isTouchOrFlingActive ||
            prefixScroll.isTouchOrFlingActive ||
            grid.isTouching ||
            grid.hasActiveMenu ||
            (popups?.hasOpenMenu == true)

    private fun notifyInteractionMaybeEnded() {
        if (!isInteracting) {
            listener.onPanelInteractionEnded()
        }
    }

    init {
        orientation = HORIZONTAL

        // Left rail (visible only in T9 mode)
        leftRail.orientation = VERTICAL
        leftRail.setPadding(dpi(4f), dpi(5f), dpi(4f), dpi(5f))
        leftRail.visibility = GONE
        railHeader.setTextSize(TypedValue.COMPLEX_UNIT_DIP, 10.5f)
        railHeader.typeface = Typeface.create("sans-serif-medium", Typeface.BOLD)
        railHeader.gravity = Gravity.CENTER
        railHeader.isSingleLine = true
        railHeader.includeFontPadding = false
        railHeader.setPadding(0, dpi(2f), 0, dpi(4f))
        leftRail.addView(railHeader, LayoutParams(LayoutParams.MATCH_PARENT, LayoutParams.WRAP_CONTENT))
        railScroll.isVerticalScrollBarEnabled = false
        railScroll.overScrollMode = OVER_SCROLL_NEVER
        railList.orientation = VERTICAL
        railScroll.addView(railList, FrameLayout.LayoutParams(LayoutParams.MATCH_PARENT, LayoutParams.WRAP_CONTENT))
        leftRail.addView(railScroll, LayoutParams(LayoutParams.MATCH_PARENT, 0, 1f))
        leftRail.addView(railDivider, LayoutParams(LayoutParams.MATCH_PARENT, dpi(1f)).apply {
            topMargin = dpi(4f)
            bottomMargin = dpi(4f)
        })
        railTabBtn.setTextSize(TypedValue.COMPLEX_UNIT_DIP, 11.5f)
        railTabBtn.typeface = Typeface.create("sans-serif-medium", Typeface.BOLD)
        railTabBtn.gravity = Gravity.CENTER
        railTabBtn.isSingleLine = true
        railTabBtn.includeFontPadding = false
        railTabBtn.setOnClickListener {
            val st = t9State ?: return@setOnClickListener
            listener.onExpandedT9ToggleSingleCharTab(!st.singleCharTab)
        }
        leftRail.addView(railTabBtn, LayoutParams(LayoutParams.MATCH_PARENT, dpi(32f)))
        addView(leftRail, LayoutParams(dpi(58f), LayoutParams.MATCH_PARENT).apply {
            leftMargin = dpi(4f)
            topMargin = dpi(5f)
            bottomMargin = dpi(6f)
        })

        // Center column
        centerCol.orientation = VERTICAL
        scroll.isVerticalScrollBarEnabled = false
        scroll.overScrollMode = OVER_SCROLL_NEVER
        scroll.addView(grid, LayoutParams(LayoutParams.MATCH_PARENT, LayoutParams.WRAP_CONTENT))
        centerCol.addView(scroll, LayoutParams(LayoutParams.MATCH_PARENT, 0, 1f))
        prefixDivider.visibility = GONE
        centerCol.addView(prefixDivider, LayoutParams(LayoutParams.MATCH_PARENT, dpi(1f)))
        prefixBar.orientation = HORIZONTAL
        prefixBar.gravity = Gravity.CENTER_VERTICAL
        prefixBar.setPadding(dpi(6f), 0, dpi(4f), 0)
        prefixBar.visibility = GONE
        prefixLabel.text = "前缀"
        prefixLabel.setTextSize(TypedValue.COMPLEX_UNIT_DIP, 11f)
        prefixLabel.typeface = Typeface.create("sans-serif-medium", Typeface.BOLD)
        prefixLabel.gravity = Gravity.CENTER_VERTICAL
        prefixLabel.isSingleLine = true
        prefixLabel.includeFontPadding = false
        prefixBar.addView(prefixLabel, LayoutParams(LayoutParams.WRAP_CONTENT, LayoutParams.MATCH_PARENT).apply {
            marginEnd = dpi(6f)
        })
        prefixScroll.isHorizontalScrollBarEnabled = false
        prefixScroll.overScrollMode = OVER_SCROLL_NEVER
        prefixRow.orientation = HORIZONTAL
        prefixRow.gravity = Gravity.CENTER_VERTICAL
        prefixScroll.addView(prefixRow, FrameLayout.LayoutParams(LayoutParams.WRAP_CONTENT, FrameLayout.LayoutParams.MATCH_PARENT))
        prefixBar.addView(prefixScroll, LayoutParams(0, LayoutParams.MATCH_PARENT, 1f))
        centerCol.addView(prefixBar, LayoutParams(LayoutParams.MATCH_PARENT, dpi(36f)))
        addView(centerCol, LayoutParams(0, LayoutParams.MATCH_PARENT, 1f))

        // Right fixed action column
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
        addView(side, LayoutParams(dpi(60f), LayoutParams.MATCH_PARENT))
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

        leftRail.background = GradientDrawable().apply {
            setColor(t.t9RailCardBg ?: t.fn)
            cornerRadius = dp(t.radiusDp.coerceAtLeast(8f))
            setStroke(dpi(if (t.borderAllKeys) t.keyBorderWidthDp else 1f), t.keyBorder ?: t.sep)
        }
        railHeader.setTextColor(t.preedit)
        railDivider.setBackgroundColor(t.sep)
        prefixDivider.setBackgroundColor(t.sep)
        prefixBar.setBackgroundColor(t.board)
        prefixLabel.setTextColor(t.muted)

        lastRenderedRailKey = null
        lastRenderedPrefixTheme = null
        t9State?.let {
            renderLeftRail(it)
            renderPrefixBar(it)
        }
        grid.invalidate()
    }

    /**
     * Standard 26-key / emoji-search candidate binding (2-pane layout, zero T9 rail overhead).
     */
    fun setCandidates(items: List<TopBar.Candidate>, ruby: List<String?>?, resetScroll: Boolean = true) {
        t9State = null
        leftRail.visibility = GONE
        prefixDivider.visibility = GONE
        prefixBar.visibility = GONE
        val sameItems = items == grid.items && grid.foldedItems.isEmpty()
        if (resetScroll && !sameItems) {
            scroll.resetInteractionState()
            grid.cancelTouch()
            popups?.hideAll()
        }
        if (resetScroll) grid.foldedExpanded = false
        grid.highlightFirstPill = true
        grid.ruby = ruby
        grid.foldedItems = emptyList()
        grid.foldedRuby = null
        grid.items = items
        if (resetScroll && !sameItems) scroll.scrollToTopProgrammatically()
    }

    /**
     * T9 3-pane expanded panel binding: left independent syllable/single-char rail, center dynamic
     * cross-column grid + lossless soft-fold drawer + independent multi-char prefix bar.
     */
    fun setT9ExpandedState(state: T9ExpandedState, resetScroll: Boolean = true) {
        val prevState = t9State
        val prevTab = prevState?.singleCharTab
        val slotChanged = prevState != null &&
            (prevState.slotStartDigit != state.slotStartDigit || prevState.slotEndDigit != state.slotEndDigit)
        t9State = state
        leftRail.visibility = VISIBLE
        if (resetScroll || prevTab != state.singleCharTab) {
            scroll.resetInteractionState()
            grid.cancelTouch()
            popups?.hideAll()
            if (resetScroll) {
                grid.foldedExpanded = false
            }
        }
        if (resetScroll || slotChanged || prevTab != state.singleCharTab) {
            railScroll.scrollToTopProgrammatically()
        }
        if (state.singleCharTab) {
            val filtered = ExpandedT9Partitioner.filterSingleCharsByPinyin(
                state.partitions.singleChars,
                state.selectedSingleCharPinyin,
            )
            grid.highlightFirstPill = false
            grid.ruby = filtered.map { it.ruby }
            grid.foldedItems = emptyList()
            grid.foldedRuby = null
            grid.items = filtered.map { it.candidate }
        } else {
            grid.highlightFirstPill = true
            grid.ruby = state.partitions.primarySentences.map { it.ruby }
            grid.foldedItems = state.partitions.foldedSentences.map { it.candidate }
            grid.foldedRuby = state.partitions.foldedSentences.map { it.ruby }
            grid.items = state.partitions.primarySentences.map { it.candidate }
        }
        renderLeftRail(state)
        renderPrefixBar(state)
        if (resetScroll || prevTab != state.singleCharTab) {
            scroll.scrollToTopProgrammatically()
        }
    }

    private fun renderLeftRail(state: T9ExpandedState) {
        val railKey = listOf(
            state.singleCharTab,
            state.slotStartDigit,
            state.slotEndDigit,
            state.slotOrdinal,
            state.slotOptions,
            state.activeSlotSyllable,
            state.leadSlotSyllable,
            state.selectedSingleCharPinyin,
            state.partitions.singleCharPinyins,
            state.partitions.singleChars.isNotEmpty(),
            theme,
        )
        if (railKey == lastRenderedRailKey) return
        lastRenderedRailKey = railKey

        val t = theme
        val pastel = t.pastel
        railList.removeAllViews()
        if (state.singleCharTab) {
            railHeader.text = "筛选"
            addRailChip(
                label = "全部",
                selected = state.selectedSingleCharPinyin == null,
                subtle = false,
                muted = false,
                useSageSelected = false,
                onClick = { listener.onExpandedT9SelectSingleCharPinyin(null) },
            )
            for (py in state.partitions.singleCharPinyins) {
                addRailChip(
                    label = py,
                    selected = py.equals(state.selectedSingleCharPinyin, ignoreCase = true),
                    subtle = false,
                    muted = false,
                    useSageSelected = false,
                    onClick = { listener.onExpandedT9SelectSingleCharPinyin(py) },
                )
            }
            railDivider.visibility = VISIBLE
            railTabBtn.visibility = VISIBLE
            railTabBtn.text = "←整句"
            val bg = pastel?.skyBg ?: if (t.dark) 0xFF3A5E7A.toInt() else t.pillBg
            val stroke = if (pastel != null && !t.dark) (t.keyBorder ?: 0xFF3D7EA6.toInt()) else if (t.dark) 0xFF7BB5DF.toInt() else t.accent
            val fg = pastel?.skyFg ?: if (t.dark) 0xFFECF7FF.toInt() else t.pillText
            railTabBtn.setTextColor(fg)
            railTabBtn.background = GradientDrawable().apply {
                setColor(bg)
                cornerRadius = dp(7f)
                setStroke(dpi(1f), stroke)
            }
        } else {
            railHeader.text = "第${state.slotOrdinal}音"
            if (state.activeSlotSyllable != null) {
                addRailChip(
                    label = "全部",
                    selected = false,
                    subtle = false,
                    muted = false,
                    useSageSelected = false,
                    accentTextOnly = true,
                    onClick = { listener.onExpandedT9ClearSlotConstraint(state.slotStartDigit, state.slotEndDigit) },
                )
            }
            var seenSame = false
            var crossDividerPlaced = false
            for (opt in state.slotOptions) {
                if (!opt.isCrossBoundary) seenSame = true
                if (opt.isCrossBoundary && seenSame && !crossDividerPlaced) {
                    crossDividerPlaced = true
                    val div = View(context)
                    div.setBackgroundColor(t.sep)
                    railList.addView(div, LayoutParams(LayoutParams.MATCH_PARENT, dpi(1f)).apply {
                        topMargin = dpi(3f)
                        bottomMargin = dpi(3f)
                        leftMargin = dpi(4f)
                        rightMargin = dpi(4f)
                    })
                }
                val isSelected = state.activeSlotSyllable != null &&
                    opt.startDigit == state.slotStartDigit &&
                    opt.endDigit == state.slotEndDigit &&
                    opt.syllable.equals(state.activeSlotSyllable, ignoreCase = true)
                val isLead = state.activeSlotSyllable == null &&
                    !opt.isCrossBoundary &&
                    opt.syllable.equals(state.leadSlotSyllable, ignoreCase = true)
                addRailChip(
                    label = opt.syllable,
                    selected = isSelected,
                    subtle = isLead,
                    muted = opt.isCrossBoundary && !isSelected,
                    useSageSelected = true,
                    onClick = {
                        if (isSelected) {
                            listener.onExpandedT9ClearSlotConstraint(opt.startDigit, opt.endDigit)
                        } else {
                            listener.onExpandedT9SelectOption(opt.startDigit, opt.endDigit, opt.syllable)
                        }
                    },
                )
            }
            val hasSingleChars = state.partitions.singleChars.isNotEmpty()
            railDivider.visibility = if (hasSingleChars) VISIBLE else GONE
            railTabBtn.visibility = if (hasSingleChars) VISIBLE else GONE
            if (hasSingleChars) {
                railTabBtn.text = "单字"
                railTabBtn.setTextColor(if (pastel != null) t.text else t.text)
                railTabBtn.background = GradientDrawable().apply {
                    setColor(if (t.borderAllKeys) t.fn else t.key)
                    cornerRadius = dp(7f)
                    if (t.borderAllKeys && t.keyBorder != null) {
                        setStroke(dpi(1f), t.sep)
                    }
                }
            }
        }
    }

    private fun addRailChip(
        label: String,
        selected: Boolean,
        subtle: Boolean,
        muted: Boolean,
        useSageSelected: Boolean,
        accentTextOnly: Boolean = false,
        onClick: () -> Unit,
    ) {
        val t = theme
        val pastel = t.pastel
        val tv = TextView(context)
        tv.text = label
        tv.setTextSize(TypedValue.COMPLEX_UNIT_DIP, if (label.length >= 5) 11f else 12.5f)
        tv.typeface = Typeface.create("sans-serif-medium", if (selected || subtle) Typeface.BOLD else Typeface.NORMAL)
        tv.gravity = Gravity.CENTER
        tv.isSingleLine = true
        tv.includeFontPadding = false
        tv.setPadding(dpi(2f), 0, dpi(2f), 0)
        when {
            selected && useSageSelected -> {
                val bg = pastel?.sageBg ?: if (t.dark) 0xFF485E3B.toInt() else 0xFFD8EBD0.toInt()
                val stroke = if (pastel != null && !t.dark) (t.keyBorder ?: 0xFF4D8A3E.toInt()) else if (t.dark) 0xFF86B36E.toInt() else 0xFF4D8A3E.toInt()
                val fg = pastel?.sageFg ?: if (t.dark) 0xFFE8F7DC.toInt() else 0xFF1E3D16.toInt()
                tv.setTextColor(fg)
                tv.background = GradientDrawable().apply {
                    setColor(bg)
                    cornerRadius = dp(7f)
                    setStroke(dpi(1.4f), stroke)
                }
            }
            selected -> {
                val bg = pastel?.skyBg ?: if (t.dark) 0xFF3A5E7A.toInt() else t.pillBg
                val stroke = if (pastel != null && !t.dark) (t.keyBorder ?: 0xFF3D7EA6.toInt()) else if (t.dark) 0xFF7BB5DF.toInt() else t.accent
                val fg = pastel?.skyFg ?: if (t.dark) 0xFFECF7FF.toInt() else t.pillText
                tv.setTextColor(fg)
                tv.background = GradientDrawable().apply {
                    setColor(bg)
                    cornerRadius = dp(7f)
                    setStroke(dpi(1.2f), stroke)
                }
            }
            subtle -> {
                tv.setTextColor(t.preedit)
                tv.background = GradientDrawable().apply {
                    setColor(if (t.borderAllKeys) t.fn else t.key)
                    cornerRadius = dp(7f)
                    setStroke(dpi(1f), t.sep)
                }
            }
            accentTextOnly -> {
                tv.setTextColor(t.preedit)
                tv.background = GradientDrawable().apply {
                    setColor(t.fn)
                    cornerRadius = dp(7f)
                }
            }
            else -> {
                tv.setTextColor(if (muted) t.muted else t.text)
                tv.background = GradientDrawable().apply {
                    setColor(if (t.borderAllKeys) t.fn else t.key)
                    cornerRadius = dp(7f)
                }
            }
        }
        tv.setOnClickListener { onClick() }
        val h = dpi(if (compact) 27f else 31f)
        railList.addView(tv, LayoutParams(LayoutParams.MATCH_PARENT, h).apply { bottomMargin = dpi(4f) })
    }

    private fun renderPrefixBar(state: T9ExpandedState) {
        val prefixes = if (state.singleCharTab) emptyList() else state.partitions.multiCharPrefixes
        if (prefixes.isEmpty()) {
            prefixDivider.visibility = GONE
            prefixBar.visibility = GONE
            lastRenderedPrefixes = emptyList()
            return
        }
        prefixDivider.visibility = VISIBLE
        prefixBar.visibility = VISIBLE
        if (prefixes == lastRenderedPrefixes && theme === lastRenderedPrefixTheme) return
        lastRenderedPrefixes = prefixes
        lastRenderedPrefixTheme = theme

        val t = theme
        prefixRow.removeAllViews()
        for ((idx, item) in prefixes.withIndex()) {
            val tv = TextView(context)
            tv.text = item.candidate.text
            tv.setTextSize(TypedValue.COMPLEX_UNIT_DIP, 13.5f)
            tv.typeface = Typeface.create("sans-serif-medium", Typeface.NORMAL)
            tv.gravity = Gravity.CENTER
            tv.isSingleLine = true
            tv.includeFontPadding = false
            tv.setPadding(dpi(10f), 0, dpi(10f), 0)
            tv.setTextColor(t.text)
            tv.background = GradientDrawable().apply {
                setColor(if (t.borderAllKeys) t.key else t.fn)
                cornerRadius = dp(8f)
                setStroke(dpi(1f), t.keyBorder ?: t.sep)
            }
            val authIdx = resolveCandidateSourceIndex(item.candidate, idx)
            tv.setOnClickListener { listener.onCandidatePicked(authIdx) }
            prefixRow.addView(tv, LayoutParams(LayoutParams.WRAP_CONTENT, dpi(if (compact) 25f else 28f)).apply {
                marginEnd = dpi(5f)
            })
        }
        prefixScroll.scrollToStartProgrammatically()
    }

    fun cancelTouch() {
        scroll.resetInteractionState()
        railScroll.resetInteractionState()
        prefixScroll.resetInteractionState()
        grid.cancelTouch()
        notifyInteractionMaybeEnded()
    }

    /** Landscape: shorter rows, narrower rails, and as many columns as the width holds (4 to 10). */
    var compact: Boolean = false
        set(value) {
            if (value == field) return
            field = value
            val pad = dpi(if (value) 5f else 6f)
            side.setPadding(dpi(5f), pad, dpi(4f), pad)
            (side.layoutParams as? LayoutParams)?.let {
                it.width = dpi(if (value) 54f else 60f)
                side.layoutParams = it
            }
            (leftRail.layoutParams as? LayoutParams)?.let {
                it.width = dpi(if (value) 52f else 58f)
                leftRail.layoutParams = it
            }
            (railTabBtn.layoutParams as? LayoutParams)?.let {
                it.height = dpi(if (value) 28f else 32f)
                railTabBtn.layoutParams = it
            }
            (prefixBar.layoutParams as? LayoutParams)?.let {
                it.height = dpi(if (value) 32f else 36f)
                prefixBar.layoutParams = it
            }
            lastRenderedRailKey = null
            t9State?.let {
                renderLeftRail(it)
                renderPrefixBar(it)
            }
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
        private val tracker = ScrollInteractionTracker(
            scheduleDelayed = { delayMs, runnable ->
                if (delayMs <= 0L) scrollHandler.post(runnable) else scrollHandler.postDelayed(runnable, delayMs)
            },
            cancelScheduled = { runnable -> scrollHandler.removeCallbacks(runnable) },
            onInteractionEnded = { notifyInteractionMaybeEnded() },
        )

        val isTouchOrFlingActive: Boolean
            get() = tracker.isActive

        fun resetInteractionState() {
            tracker.reset()
        }

        fun scrollToTopProgrammatically() {
            tracker.runProgrammaticScroll { scrollTo(0, 0) }
        }

        override fun dispatchTouchEvent(ev: MotionEvent): Boolean {
            val action = ev.actionMasked
            if (action == MotionEvent.ACTION_DOWN) {
                tracker.onTouchDown()
            }
            return try {
                super.dispatchTouchEvent(ev)
            } finally {
                if (action == MotionEvent.ACTION_UP || action == MotionEvent.ACTION_CANCEL) {
                    tracker.onTouchUpOrCancel()
                }
            }
        }

        override fun onScrollChanged(l: Int, t: Int, oldl: Int, oldt: Int) {
            super.onScrollChanged(l, t, oldl, oldt)
            tracker.onScrollChanged(t != oldt)
        }

        override fun onDetachedFromWindow() {
            resetInteractionState()
            super.onDetachedFromWindow()
        }
    }

    private inner class TrackingHorizontalScrollView(context: Context) : HorizontalScrollView(context) {
        private val scrollHandler = Handler(Looper.getMainLooper())
        private val tracker = ScrollInteractionTracker(
            scheduleDelayed = { delayMs, runnable ->
                if (delayMs <= 0L) scrollHandler.post(runnable) else scrollHandler.postDelayed(runnable, delayMs)
            },
            cancelScheduled = { runnable -> scrollHandler.removeCallbacks(runnable) },
            onInteractionEnded = { notifyInteractionMaybeEnded() },
        )

        val isTouchOrFlingActive: Boolean
            get() = tracker.isActive

        fun resetInteractionState() {
            tracker.reset()
        }

        fun scrollToStartProgrammatically() {
            tracker.runProgrammaticScroll { scrollTo(0, 0) }
        }

        override fun dispatchTouchEvent(ev: MotionEvent): Boolean {
            val action = ev.actionMasked
            if (action == MotionEvent.ACTION_DOWN) {
                tracker.onTouchDown()
            }
            return try {
                super.dispatchTouchEvent(ev)
            } finally {
                if (action == MotionEvent.ACTION_UP || action == MotionEvent.ACTION_CANCEL) {
                    tracker.onTouchUpOrCancel()
                }
            }
        }

        override fun onScrollChanged(l: Int, t: Int, oldl: Int, oldt: Int) {
            super.onScrollChanged(l, t, oldl, oldt)
            tracker.onScrollChanged(l != oldl)
        }

        override fun onDetachedFromWindow() {
            resetInteractionState()
            super.onDetachedFromWindow()
        }
    }

    private data class GridCellEntry(
        val cellId: Int,
        val visualIndex: Int,
        val candidate: TopBar.Candidate,
        val rubyText: String?,
        val rect: RectF,
        val isFolded: Boolean,
    )

    private inner class Grid(context: Context) : View(context) {
        private var cols = 4
        private val rowH get() = dp(if (compact) 42f else 50f)
        private val paint = Paint(Paint.ANTI_ALIAS_FLAG)
        private val textPaint = Paint(Paint.ANTI_ALIAS_FLAG).apply { textAlign = Paint.Align.CENTER }
        private val rubyPaint = Paint(Paint.ANTI_ALIAS_FLAG).apply { textAlign = Paint.Align.CENTER }
        private val foldPaint = Paint(Paint.ANTI_ALIAS_FLAG)
        private val cells = ArrayList<GridCellEntry>()
        private var foldBarRect: RectF? = null
        private val slop = ViewConfiguration.get(context).scaledTouchSlop
        private val mainHandler = Handler(Looper.getMainLooper())
        private var downX = 0f
        private var downY = 0f
        private var downCellId = -1
        private var pressedCellId = -1
        private var menuCellId = -1
        private var pressedFoldBar = false
        private var fingerDown = false
        private val longPress = Runnable { openMenu() }

        val isTouching: Boolean
            get() = fingerDown

        val hasActiveMenu: Boolean
            get() = menuCellId >= 0

        var highlightFirstPill: Boolean = true
        var ruby: List<String?>? = null
        var foldedItems: List<TopBar.Candidate> = emptyList()
        var foldedRuby: List<String?>? = null
        var foldedExpanded: Boolean = false
            set(value) {
                if (field == value) return
                field = value
                requestLayout()
                invalidate()
            }

        var items: List<TopBar.Candidate> = emptyList()
            set(value) {
                field = value
                requestLayout()
                invalidate()
            }

        private fun faceOf(c: TopBar.Candidate): Typeface = if (c.emoji) EmojiFont.typeface else Typeface.DEFAULT

        private fun packRun(
            runItems: List<TopBar.Candidate>,
            runRuby: List<String?>?,
            width: Float,
            startY: Float,
            isFolded: Boolean,
            startCellId: Int,
        ): Float {
            if (runItems.isEmpty()) return startY
            val cellW = width / cols
            textPaint.textSize = ReadableTextMetrics.clampTextPx(dp(18f), density)
            rubyPaint.textSize = ReadableTextMetrics.clampTextPx(dp(10.5f), density)
            var col = 0
            var row = 0
            for ((i, c) in runItems.withIndex()) {
                textPaint.typeface = faceOf(c)
                val displayText = if (c.fromPc) c.text + "⁺" else c.text
                val textW = textPaint.measureText(displayText)
                val rubyText = runRuby?.getOrNull(i)
                val rubyW = rubyText?.let { rubyPaint.measureText(it) } ?: 0f
                val need = max(textW, rubyW) + dp(24f)
                val span = ceil(need / cellW).toInt().coerceIn(1, cols)
                if (col + span > cols) {
                    col = 0
                    row++
                }
                val top = startY + row * rowH
                cells += GridCellEntry(
                    cellId = startCellId + i,
                    visualIndex = i,
                    candidate = c,
                    rubyText = rubyText,
                    rect = RectF(col * cellW, top, (col + span) * cellW, top + rowH),
                    isFolded = isFolded,
                )
                col += span
            }
            return startY + (row + 1) * rowH
        }

        private fun pack(width: Float): Float {
            cells.clear()
            foldBarRect = null
            if (width <= 0f) return 0f
            cols = if (compact) (width / dp(92f)).toInt().coerceIn(4, 10) else 4
            var y = packRun(items, ruby, width, startY = 0f, isFolded = false, startCellId = 0)
            if (foldedItems.isNotEmpty()) {
                val barTop = y + dp(6f)
                val barBottom = barTop + dp(34f)
                foldBarRect = RectF(dp(6f), barTop, width - dp(6f), barBottom)
                y = barBottom + dp(6f)
                if (foldedExpanded) {
                    y = packRun(foldedItems, foldedRuby, width, startY = y, isFolded = true, startCellId = items.size)
                }
            }
            return y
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
            textPaint.textSize = ReadableTextMetrics.clampTextPx(dp(18f), density)
            rubyPaint.textSize = ReadableTextMetrics.clampTextPx(dp(10.5f), density)
            rubyPaint.color = theme.preedit
            val fm = textPaint.fontMetrics
            val rfm = rubyPaint.fontMetrics
            val pillR = dp(theme.pillRadiusDp)
            for (entry in cells) {
                val r = entry.rect
                if (entry.cellId == pressedCellId || entry.cellId == menuCellId) {
                    paint.style = Paint.Style.FILL
                    paint.color = theme.pressed
                    canvas.drawRect(r, paint)
                }
                paint.style = Paint.Style.FILL
                paint.color = theme.sep
                canvas.drawRect(r.right - dp(1f), r.top, r.right, r.bottom, paint)
                canvas.drawRect(r.left, r.bottom - dp(1f), r.right, r.bottom, paint)

                val c = entry.candidate
                textPaint.typeface = faceOf(c)
                val text = if (c.fromPc) c.text + "⁺" else c.text
                val rubyText = entry.rubyText
                val textCy = if (rubyText != null) r.centerY() - dp(7f) else r.centerY()
                val baseline = textCy - (fm.ascent + fm.descent) / 2f
                val isTopPill = highlightFirstPill && !entry.isFolded && entry.visualIndex == 0
                if (isTopPill) {
                    val tw = textPaint.measureText(text)
                    val half = if (rubyText != null) dp(13.5f) else dp(14.5f)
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
                    textPaint.color = if (entry.isFolded || c.isTailCompletion) theme.muted else theme.text
                }
                canvas.drawText(text, r.centerX(), baseline, textPaint)
                if (rubyText != null) {
                    canvas.drawText(rubyText, r.centerX(), r.centerY() + dp(14f) - (rfm.ascent + rfm.descent) / 2f, rubyPaint)
                }
            }

            // Lossless soft-fold toggle bar ("已折叠低置信词 (N) ▾" / "收起低置信词 (N) ▴")
            val bar = foldBarRect
            if (bar != null && foldedItems.isNotEmpty()) {
                val r = dp(8f)
                paint.style = Paint.Style.FILL
                paint.color = if (pressedFoldBar) theme.pressed else theme.fn
                canvas.drawRoundRect(bar, r, r, paint)
                paint.style = Paint.Style.STROKE
                paint.strokeWidth = dp(1f)
                paint.color = theme.keyBorder ?: theme.sep
                canvas.drawRoundRect(bar, r, r, paint)
                paint.style = Paint.Style.FILL

                val leftTitle = if (foldedExpanded) {
                    "收起低置信词 (${foldedItems.size}) ▴"
                } else {
                    "已折叠低置信词 (${foldedItems.size}) ▾"
                }
                val rightHint = if (foldedExpanded) "点击收起" else "零误删可展开"
                foldPaint.typeface = Typeface.create("sans-serif-medium", Typeface.NORMAL)
                foldPaint.textSize = ReadableTextMetrics.clampTextPx(dp(11f), density)
                foldPaint.textAlign = Paint.Align.LEFT
                foldPaint.color = theme.text
                val lfm = foldPaint.fontMetrics
                canvas.drawText(leftTitle, bar.left + dp(10f), bar.centerY() - (lfm.ascent + lfm.descent) / 2f, foldPaint)

                val leftW = foldPaint.measureText(leftTitle)
                foldPaint.typeface = Typeface.DEFAULT
                foldPaint.textSize = ReadableTextMetrics.clampTextPx(dp(10f), density)
                val rightW = foldPaint.measureText(rightHint)
                if (leftW + rightW + dp(28f) <= bar.width()) {
                    foldPaint.textAlign = Paint.Align.RIGHT
                    foldPaint.color = theme.muted
                    val hfm = foldPaint.fontMetrics
                    canvas.drawText(rightHint, bar.right - dp(10f), bar.centerY() - (hfm.ascent + hfm.descent) / 2f, foldPaint)
                }
            }
        }

        private fun entryAt(x: Float, y: Float): GridCellEntry? =
            cells.firstOrNull { it.rect.contains(x, y) }

        private fun entryById(id: Int): GridCellEntry? =
            cells.firstOrNull { it.cellId == id }

        private fun openMenu() {
            val entry = entryById(downCellId) ?: return
            val ov = popups ?: return
            val authIdx = resolveCandidateSourceIndex(entry.candidate, entry.visualIndex)
            val menu = listener.candidateMenu(authIdx) ?: return
            parent?.requestDisallowInterceptTouchEvent(true)
            menuCellId = entry.cellId
            pressedCellId = -1
            val (ox, oy) = ov.offsetOf(this)
            ov.showMenu(RectF(entry.rect).apply { offset(ox, oy) }, menu)
            if (listener.hapticsEnabled()) performHapticFeedback(HapticFeedbackConstants.LONG_PRESS)
            invalidate()
        }

        fun cancelTouch() {
            mainHandler.removeCallbacks(longPress)
            if (menuCellId >= 0) popups?.hideAll()
            fingerDown = false
            downCellId = -1
            pressedCellId = -1
            menuCellId = -1
            pressedFoldBar = false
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
                    val hitFold = foldBarRect?.contains(ev.x, ev.y) == true
                    pressedFoldBar = hitFold
                    val hitEntry = if (hitFold) null else entryAt(ev.x, ev.y)
                    downCellId = hitEntry?.cellId ?: -1
                    pressedCellId = downCellId
                    menuCellId = -1
                    mainHandler.removeCallbacks(longPress)
                    if (downCellId >= 0) mainHandler.postDelayed(longPress, 380L)
                    invalidate()
                }
                MotionEvent.ACTION_MOVE -> {
                    val ov = popups
                    if (menuCellId >= 0 && ov != null) {
                        val (ox, oy) = ov.offsetOf(this)
                        ov.selectMenuAt(ev.x + ox, ev.y + oy)
                    } else if (abs(ev.x - downX) >= slop || abs(ev.y - downY) >= slop) {
                        mainHandler.removeCallbacks(longPress)
                        if (pressedCellId >= 0 || pressedFoldBar) {
                            pressedCellId = -1
                            pressedFoldBar = false
                            invalidate()
                        }
                    }
                }
                MotionEvent.ACTION_UP -> {
                    fingerDown = false
                    mainHandler.removeCallbacks(longPress)
                    val ov = popups
                    val menuForId = menuCellId
                    val wasFoldBar = pressedFoldBar
                    pressedCellId = -1
                    menuCellId = -1
                    pressedFoldBar = false
                    invalidate()
                    if (menuForId >= 0 && ov != null) {
                        val entry = entryById(menuForId)
                        if (entry != null) {
                            val authIdx = resolveCandidateSourceIndex(entry.candidate, entry.visualIndex)
                            val picked = ov.selectedMenuItem()
                            if (picked >= 0) {
                                ov.hideAll()
                                listener.onCandidateMenuPicked(authIdx, picked)
                            } else {
                                ov.pinMenu { listener.onCandidateMenuPicked(authIdx, it) }
                            }
                        } else {
                            ov.hideAll()
                        }
                    } else if (abs(ev.x - downX) < slop && abs(ev.y - downY) < slop) {
                        if (wasFoldBar && foldBarRect?.contains(ev.x, ev.y) == true) {
                            foldedExpanded = !foldedExpanded
                            if (listener.hapticsEnabled()) performHapticFeedback(HapticFeedbackConstants.KEYBOARD_TAP)
                        } else {
                            entryAt(ev.x, ev.y)?.let { entry ->
                                val authIdx = resolveCandidateSourceIndex(entry.candidate, entry.visualIndex)
                                listener.onCandidatePicked(authIdx)
                            }
                        }
                    }
                    notifyInteractionMaybeEnded()
                }
                MotionEvent.ACTION_CANCEL -> {
                    fingerDown = false
                    mainHandler.removeCallbacks(longPress)
                    if (menuCellId >= 0) popups?.hideAll()
                    pressedCellId = -1
                    menuCellId = -1
                    pressedFoldBar = false
                    invalidate()
                    notifyInteractionMaybeEnded()
                }
            }
            return true
        }
    }
}
