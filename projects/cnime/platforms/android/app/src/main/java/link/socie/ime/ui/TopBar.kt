package link.socie.ime.ui

import android.annotation.SuppressLint
import android.content.Context
import android.content.res.ColorStateList
import android.graphics.Color
import android.graphics.Typeface
import android.graphics.drawable.GradientDrawable
import android.graphics.drawable.InsetDrawable
import android.graphics.drawable.RippleDrawable
import android.os.Handler
import android.os.Looper
import android.text.SpannableStringBuilder
import android.text.Spanned
import android.text.TextUtils
import android.text.style.AbsoluteSizeSpan
import android.text.style.ForegroundColorSpan
import android.text.style.SuperscriptSpan
import android.util.TypedValue
import android.view.Gravity
import android.view.MotionEvent
import android.view.View
import android.view.ViewGroup
import android.widget.FrameLayout
import android.widget.HorizontalScrollView
import android.widget.ImageView
import android.widget.LinearLayout
import android.widget.TextView
import link.socie.ime.R

/**
 * The 52 dp strip above the keys. One of: the toolbar (status chip + tools), the composing view
 * (pinyin and link status on top, candidates below), the expanded-candidates header, the
 * password privacy pill, the symbol panel's category tabs (text, or emoji icons), or the code
 * point bar of 全部分区.
 */
@SuppressLint("ViewConstructor")
class TopBar(context: Context, private val listener: Listener) : LinearLayout(context) {

    interface Listener {
        fun onCandidatePicked(index: Int)
        fun onExpandCandidates()
        fun onCollapseCandidates()
        fun onToolbarAction(action: ToolbarAction)
        fun onSymbolCategory(index: Int)
        /** ☰: every symbol category at once. */
        fun onSymbolPicker()
        /** The 码位 chip of 全部分区: type a code point. */
        fun onCodeChip()
        fun onCodeInsert()
        fun onToggleRuby()
        /** 🔍 on the emoji tabs: find emoji by typing pinyin. */
        fun onEmojiSearch()
        fun onPredictionPicked(index: Int)
        fun onPredictionDismiss()
        fun onClipboardPillPaste()
        fun onClipboardPillDismiss()
        /** Tapping a locked T9 syllable chip (e.g. `pu ×`) unlocks from [index] onward. */
        fun onUnlockT9Syllable(index: Int) {}
        /** Tapping an unlocked or constrained T9 syllable pill in the top bar. */
        fun onT9SyllablePillClick(pill: T9SyllablePill) {}
        /** Tapping the toolbar's link status chip (e.g. reconnect PC or inspect active channel). */
        fun onLinkStatusClick() {}
        /** Long-pressing the toolbar's link status chip opens the collaboration settings tab. */
        fun onLinkStatusLongClick() {}
        /** Called when touch/fling interaction on the collapsed candidate strip finishes. */
        fun onCandidateStripInteractionEnded() {}
    }

    enum class ToolbarAction { CLIPBOARD, EDIT, SCRIPT, LAYOUT, PUNCT, SKIN, SETTINGS, HIDE }
    enum class Tone { OK, WARN, OFF }

    /**
     * [emoji]: drawn with [EmojiFont].
     * [isTailCompletion]: Tier 1 T9 prediction assuming extra unpressed digits (drawn with muted secondary style).
     * [isLowConfidence]: PC neural-cliff soft-folded candidate (hidden from collapsed strip, collapsible in expanded panel).
     * [sourceIndex]: authoritative index in the service's full `candidates` list (`-1` falls back to visual index).
     */
    data class Candidate(
        val text: String,
        val fromPc: Boolean,
        val emoji: Boolean = false,
        val isTailCompletion: Boolean = false,
        val isLowConfidence: Boolean = false,
        val sourceIndex: Int = -1,
    )

    /** One clickable T9 syllable pill rendered in the composing or expanded top bar. */
    data class T9SyllablePill(
        val startDigit: Int,
        val endDigit: Int,
        val syllable: String,
        val slotOrdinal: Int,
        val isLocked: Boolean,
        val isAmbiguous: Boolean,
        val isFocused: Boolean,
    )
    data class LinkStatus(
        val text: String,
        val tone: Tone,
        val compactText: String = text,
        val clickable: Boolean = false,
        val contentDescription: String = text,
    )

    private enum class Mode { TOOLBAR, COMPOSING, HEAD, PREDICTION, CLIPBOARD_PILL, PRIVACY, TABS, EMOJI_TABS, CODE }

    private val density = resources.displayMetrics.density
    private fun dp(v: Float) = v * density
    private fun dpi(v: Float) = (v * density + 0.5f).toInt()

    private var theme: KeyboardTheme = Skins.of(Skins.COSMIC, false)
    private var mode = Mode.TOOLBAR
    private var link = LinkStatus("本机", Tone.OFF)
    private var pinyin = ""
    private var lockedT9Syllables: List<String> = emptyList()
    private var t9Pills: List<T9SyllablePill> = emptyList()
    private var t9TrailingText: String = ""
    private var candidates: List<Candidate> = emptyList()
    private var lastRenderedCandidates: List<Candidate> = emptyList()
    private var lastRenderedCandTheme: KeyboardTheme? = null
    private var lastRenderedLocked: List<String> = emptyList()
    private var lastRenderedLockedTheme: KeyboardTheme? = null
    private var lastRenderedPills: List<T9SyllablePill> = emptyList()
    private var lastRenderedTrailing: String = ""
    private var lastRenderedPillsTheme: KeyboardTheme? = null
    private var lastRenderedPillsMode: Mode? = null
    private val candChips = ArrayList<TextView>()
    private val lockedChips = ArrayList<TextView>()
    private val headLockedChips = ArrayList<TextView>()
    private val composingPillChips = ArrayList<TextView>()
    private val headPillChips = ArrayList<TextView>()
    private data class StatusCache(
        val text: String,
        val tone: Tone,
        val clickable: Boolean,
        val contentDescription: String,
        val borderMode: Boolean,
        val theme: KeyboardTheme,
        val radiusDp: Float,
    )
    private val statusCaches = HashMap<TextView, StatusCache>()
    private var predictions: List<Candidate> = emptyList()
    private var clipboardPillText: String = ""
    private var tabs: List<String> = emptyList()
    private var selectedTab = 0
    private var showAll = false
    private var allActive = false
    private var halfPunct = false
    private var traditional = false
    private var zhT9: Boolean? = null
    private var activeTool: ToolbarAction? = null
    private var rubyOn = false
    private var flash: String? = null
    private val clearFlash = Runnable {
        flash = null
        render()
    }

    private val content = FrameLayout(context)
    private val divider = View(context)

    private val toolbar = LinearLayout(context)
    private val chipSlot = FrameLayout(context)
    private val chip = TextView(context)
    private val tools = ArrayList<Triple<ImageView, Int, ToolbarAction>>()
    private val scriptBox = FrameLayout(context)
    private val scriptPill = TextView(context)
    private val layoutBox = FrameLayout(context)
    private val layoutPill = TextView(context)
    private val punctBox = FrameLayout(context)
    private val punctPill = TextView(context)

    private var compact = false
    private val composing = LinearLayout(context)
    private val composingColumn = LinearLayout(context)
    private val composingLine = LinearLayout(context)
    private val lockedScroll = MaxWidthHorizontalScrollView(context)
    private val lockedRow = LinearLayout(context)
    private val t9PillScroll = MaxWidthHorizontalScrollView(context)
    private val t9PillRow = LinearLayout(context)
    private val t9TrailingView = TextView(context)
    private val pinyinView = TextView(context)
    private val pill = TextView(context)
    private val candScroll = TrackingHorizontalScrollView(context)
    private val candRow = LinearLayout(context)
    private val expandDivider = View(context)
    private val expandButton = ImageView(context)

    /** True while the user is touching or horizontally flinging the collapsed candidate strip. */
    val isCandidateStripInteracting: Boolean
        get() = mode == Mode.COMPOSING && candScroll.isTouchOrFlingActive

    fun cancelCandidateStripInteraction() {
        candScroll.resetInteractionState()
    }

    private fun notifyCandidateStripInteractionMaybeEnded() {
        if (!candScroll.isTouchOrFlingActive) {
            listener.onCandidateStripInteractionEnded()
        }
    }

    private val head = LinearLayout(context)
    private val headLeftBox = LinearLayout(context)
    private val headLockedScroll = MaxWidthHorizontalScrollView(context)
    private val headLockedRow = LinearLayout(context)
    private val headPillScroll = HorizontalScrollView(context)
    private val headPillRow = LinearLayout(context)
    private val headTrailingView = TextView(context)
    private val headPinyin = TextView(context)
    private val rubyPill = TextView(context)
    private val headPill = TextView(context)
    private val headDivider = View(context)
    private val collapseButton = ImageView(context)

    private val predictionBar = LinearLayout(context)
    private val predDismiss = TextView(context)
    private val predDivider = View(context)
    private val predScroll = HorizontalScrollView(context)
    private val predRow = LinearLayout(context)

    private val clipPillBar = LinearLayout(context)
    private val clipPillChip = TextView(context)
    private val clipPillDismiss = TextView(context)

    private val privacy = FrameLayout(context)
    private val privacyPill = TextView(context)

    private val tabsBar = LinearLayout(context)
    private val tabsScroll = HorizontalScrollView(context)
    private val tabsRow = LinearLayout(context)
    private val tabsDivider = View(context)
    private val allButton = ImageView(context)
    private val searchButton = ImageView(context)
    private val tabViews = ArrayList<View>()

    private val code = LinearLayout(context)
    private val codeChip = LinearLayout(context)
    private val codeLabel = TextView(context)
    private val codeValue = TextView(context)
    private val codeGlyph = TextView(context)
    private val codeName = TextView(context)
    private val codeInsert = TextView(context)
    private val codeDivider = View(context)
    private val codeAll = ImageView(context)

    init {
        orientation = VERTICAL
        addView(content, LayoutParams(LayoutParams.MATCH_PARENT, dpi(51f)))
        addView(divider, LayoutParams(LayoutParams.MATCH_PARENT, dpi(1f)))

        // Toolbar
        toolbar.orientation = HORIZONTAL
        toolbar.gravity = Gravity.CENTER_VERTICAL
        toolbar.setPadding(dpi(8f), 0, dpi(2f), 0)
        chip.setTextSize(TypedValue.COMPLEX_UNIT_DIP, 12f)
        chip.gravity = Gravity.CENTER_VERTICAL
        chip.setPadding(dpi(8f), 0, dpi(8f), 0)
        chip.compoundDrawablePadding = dpi(5f)
        chip.isSingleLine = true
        chip.ellipsize = TextUtils.TruncateAt.END
        chip.setOnClickListener {
            if (link.clickable) listener.onLinkStatusClick()
        }
        chip.setOnLongClickListener {
            listener.onLinkStatusLongClick()
            true
        }
        chipSlot.setOnClickListener {
            if (link.clickable) listener.onLinkStatusClick()
        }
        chipSlot.setOnLongClickListener {
            listener.onLinkStatusLongClick()
            true
        }
        // Place chip inside a weight=1f full-height slot so narrow 360dp phones NEVER push
        // right-side toolbar icons off-screen and the vertical touch target stays >= 48dp (51dp).
        chipSlot.addView(
            chip,
            FrameLayout.LayoutParams(
                FrameLayout.LayoutParams.WRAP_CONTENT,
                dpi(26f),
                Gravity.START or Gravity.CENTER_VERTICAL,
            ).apply { marginEnd = dpi(4f) },
        )
        toolbar.addView(chipSlot, LayoutParams(0, LayoutParams.MATCH_PARENT, 1f))
        addTool(R.drawable.ic_clipboard, "剪贴板历史", ToolbarAction.CLIPBOARD)
        addTool(R.drawable.ic_cursor, "光标与编辑", ToolbarAction.EDIT)
        scriptPill.setTextSize(TypedValue.COMPLEX_UNIT_DIP, 12.5f)
        scriptPill.typeface = Typeface.create("sans-serif-medium", Typeface.NORMAL)
        scriptPill.gravity = Gravity.CENTER
        scriptPill.includeFontPadding = false
        scriptPill.minWidth = dpi(26f)
        scriptPill.setPadding(dpi(5f), 0, dpi(5f), 0)
        scriptBox.addView(scriptPill, FrameLayout.LayoutParams(FrameLayout.LayoutParams.WRAP_CONTENT, dpi(24f), Gravity.CENTER))
        scriptBox.contentDescription = "切换简体与繁体输出"
        scriptBox.isClickable = true
        scriptBox.setOnClickListener { listener.onToolbarAction(ToolbarAction.SCRIPT) }
        toolbar.addView(scriptBox, LayoutParams(dpi(34f), LayoutParams.MATCH_PARENT))
        layoutPill.setTextSize(TypedValue.COMPLEX_UNIT_DIP, 12f)
        layoutPill.typeface = Typeface.create("sans-serif-medium", Typeface.NORMAL)
        layoutPill.gravity = Gravity.CENTER
        layoutPill.includeFontPadding = false
        layoutPill.minWidth = dpi(30f)
        layoutPill.setPadding(dpi(5f), 0, dpi(5f), 0)
        layoutBox.addView(layoutPill, FrameLayout.LayoutParams(FrameLayout.LayoutParams.WRAP_CONTENT, dpi(24f), Gravity.CENTER))
        layoutBox.contentDescription = "切换 26 键与九宫格"
        layoutBox.isClickable = true
        layoutBox.setOnClickListener { listener.onToolbarAction(ToolbarAction.LAYOUT) }
        toolbar.addView(layoutBox, LayoutParams(dpi(36f), LayoutParams.MATCH_PARENT))
        // 「，。」/「,.」: Chinese types full-width punctuation, or half-width with this on.
        punctPill.setTextSize(TypedValue.COMPLEX_UNIT_DIP, 14f)
        punctPill.typeface = Typeface.create("sans-serif-medium", Typeface.NORMAL)
        punctPill.gravity = Gravity.CENTER
        punctPill.includeFontPadding = false
        punctPill.minWidth = dpi(28f)
        punctPill.setPadding(dpi(4f), 0, dpi(4f), 0)
        punctBox.addView(punctPill, FrameLayout.LayoutParams(FrameLayout.LayoutParams.WRAP_CONTENT, dpi(24f), Gravity.CENTER))
        punctBox.contentDescription = "中英文标点"
        punctBox.isClickable = true
        punctBox.setOnClickListener { listener.onToolbarAction(ToolbarAction.PUNCT) }
        toolbar.addView(punctBox, LayoutParams(dpi(36f), LayoutParams.MATCH_PARENT))
        addTool(R.drawable.ic_palette, "换皮肤", ToolbarAction.SKIN)
        addTool(R.drawable.ic_sliders, "设置", ToolbarAction.SETTINGS)
        addTool(R.drawable.ic_chevron_down, "收起键盘", ToolbarAction.HIDE)
        content.addView(toolbar, matchFrame())

        // Composing: see arrangeComposing() for the portrait and landscape arrangements.
        composing.orientation = HORIZONTAL
        composing.gravity = Gravity.CENTER_VERTICAL
        composingColumn.orientation = VERTICAL
        composingLine.orientation = HORIZONTAL
        composingLine.gravity = Gravity.CENTER_VERTICAL
        lockedScroll.isHorizontalScrollBarEnabled = false
        lockedScroll.overScrollMode = OVER_SCROLL_NEVER
        lockedScroll.visibility = GONE
        lockedRow.orientation = HORIZONTAL
        lockedRow.gravity = Gravity.CENTER_VERTICAL
        lockedScroll.addView(
            lockedRow,
            FrameLayout.LayoutParams(FrameLayout.LayoutParams.WRAP_CONTENT, FrameLayout.LayoutParams.MATCH_PARENT),
        )
        t9PillScroll.isHorizontalScrollBarEnabled = false
        t9PillScroll.overScrollMode = OVER_SCROLL_NEVER
        t9PillScroll.visibility = GONE
        t9PillRow.orientation = HORIZONTAL
        t9PillRow.gravity = Gravity.CENTER_VERTICAL
        t9TrailingView.setTextSize(TypedValue.COMPLEX_UNIT_DIP, 12f)
        t9TrailingView.isSingleLine = true
        t9TrailingView.includeFontPadding = false
        t9TrailingView.visibility = GONE
        t9PillRow.addView(t9TrailingView, LayoutParams(LayoutParams.WRAP_CONTENT, LayoutParams.WRAP_CONTENT))
        t9PillScroll.addView(
            t9PillRow,
            FrameLayout.LayoutParams(FrameLayout.LayoutParams.WRAP_CONTENT, FrameLayout.LayoutParams.MATCH_PARENT),
        )
        pinyinView.setTextSize(TypedValue.COMPLEX_UNIT_DIP, 14f)
        pinyinView.isSingleLine = true
        pinyinView.ellipsize = TextUtils.TruncateAt.START
        stylePill(pill, 10.5f, 7f)
        pill.minWidth = dpi(54f)
        pill.maxWidth = dpi(116f)
        pill.ellipsize = TextUtils.TruncateAt.END
        candScroll.isHorizontalScrollBarEnabled = false
        candScroll.overScrollMode = OVER_SCROLL_NEVER
        candRow.orientation = HORIZONTAL
        candRow.gravity = Gravity.CENTER_VERTICAL
        candRow.setPadding(dpi(6f), 0, dpi(6f), 0)
        candScroll.addView(candRow, FrameLayout.LayoutParams(FrameLayout.LayoutParams.WRAP_CONTENT, FrameLayout.LayoutParams.MATCH_PARENT))
        styleIconButton(expandButton, "展开候选")
        expandButton.setOnClickListener { listener.onExpandCandidates() }
        arrangeComposing()
        content.addView(composing, matchFrame())

        // Expanded-candidates header: pinyin/T9 pills, 注音 switch, compact PC status pill, collapse.
        head.orientation = HORIZONTAL
        head.gravity = Gravity.CENTER_VERTICAL
        head.setPadding(dpi(8f), 0, 0, 0)
        headLeftBox.orientation = HORIZONTAL
        headLeftBox.gravity = Gravity.CENTER_VERTICAL
        headLockedScroll.isHorizontalScrollBarEnabled = false
        headLockedScroll.overScrollMode = OVER_SCROLL_NEVER
        headLockedScroll.maxWidthFraction = 0.35f
        headLockedScroll.visibility = GONE
        headLockedRow.orientation = HORIZONTAL
        headLockedRow.gravity = Gravity.CENTER_VERTICAL
        headLockedScroll.addView(
            headLockedRow,
            FrameLayout.LayoutParams(FrameLayout.LayoutParams.WRAP_CONTENT, FrameLayout.LayoutParams.MATCH_PARENT),
        )
        headPillScroll.isHorizontalScrollBarEnabled = false
        headPillScroll.overScrollMode = OVER_SCROLL_NEVER
        headPillScroll.visibility = GONE
        headPillRow.orientation = HORIZONTAL
        headPillRow.gravity = Gravity.CENTER_VERTICAL
        headTrailingView.setTextSize(TypedValue.COMPLEX_UNIT_DIP, 12.5f)
        headTrailingView.isSingleLine = true
        headTrailingView.includeFontPadding = false
        headTrailingView.visibility = GONE
        headPillRow.addView(headTrailingView, LayoutParams(LayoutParams.WRAP_CONTENT, LayoutParams.WRAP_CONTENT))
        headPillScroll.addView(
            headPillRow,
            FrameLayout.LayoutParams(FrameLayout.LayoutParams.WRAP_CONTENT, FrameLayout.LayoutParams.MATCH_PARENT),
        )
        headPinyin.setTextSize(TypedValue.COMPLEX_UNIT_DIP, 15f)
        headPinyin.isSingleLine = true
        headPinyin.ellipsize = TextUtils.TruncateAt.START
        headLeftBox.addView(headLockedScroll, LayoutParams(LayoutParams.WRAP_CONTENT, LayoutParams.MATCH_PARENT))
        headLeftBox.addView(headPillScroll, LayoutParams(0, LayoutParams.MATCH_PARENT, 1f))
        headLeftBox.addView(headPinyin, LayoutParams(0, LayoutParams.WRAP_CONTENT, 1f))
        head.addView(headLeftBox, LayoutParams(0, LayoutParams.MATCH_PARENT, 1f))
        rubyPill.setTextSize(TypedValue.COMPLEX_UNIT_DIP, 11.5f)
        rubyPill.gravity = Gravity.CENTER
        rubyPill.isSingleLine = true
        rubyPill.includeFontPadding = false
        rubyPill.setPadding(dpi(8f), 0, dpi(8f), 0)
        rubyPill.contentDescription = "候选注音"
        rubyPill.setOnClickListener { listener.onToggleRuby() }
        head.addView(rubyPill, LayoutParams(LayoutParams.WRAP_CONTENT, dpi(24f)).apply { marginStart = dpi(5f) })
        stylePill(headPill, 10.5f, 7f)
        headPill.minWidth = dpi(52f)
        headPill.maxWidth = dpi(108f)
        headPill.ellipsize = TextUtils.TruncateAt.END
        head.addView(headPill, LayoutParams(LayoutParams.WRAP_CONTENT, dpi(22f)).apply { marginStart = dpi(5f); marginEnd = dpi(6f) })
        head.addView(headDivider, LayoutParams(dpi(1f), LayoutParams.MATCH_PARENT))
        styleIconButton(collapseButton, "收起候选")
        collapseButton.setOnClickListener { listener.onCollapseCandidates() }
        head.addView(collapseButton, LayoutParams(dpi(42f), LayoutParams.MATCH_PARENT))
        content.addView(head, matchFrame())

        // Next-word predictions: ✕ dismiss on left, horizontally scrollable plain chips (no highlight pill).
        predictionBar.orientation = HORIZONTAL
        predictionBar.gravity = Gravity.CENTER_VERTICAL
        predDismiss.text = "✕"
        predDismiss.setTextSize(TypedValue.COMPLEX_UNIT_DIP, 15f)
        predDismiss.gravity = Gravity.CENTER
        predDismiss.contentDescription = "关闭下一词联想"
        predDismiss.isClickable = true
        predDismiss.isFocusable = true
        predDismiss.setOnClickListener { listener.onPredictionDismiss() }
        predictionBar.addView(predDismiss, LayoutParams(dpi(40f), LayoutParams.MATCH_PARENT))
        predictionBar.addView(predDivider, LayoutParams(dpi(1f), LayoutParams.MATCH_PARENT))
        predScroll.isHorizontalScrollBarEnabled = false
        predScroll.overScrollMode = OVER_SCROLL_NEVER
        predRow.orientation = HORIZONTAL
        predRow.gravity = Gravity.CENTER_VERTICAL
        predRow.setPadding(dpi(6f), 0, dpi(6f), 0)
        predScroll.addView(
            predRow,
            FrameLayout.LayoutParams(FrameLayout.LayoutParams.WRAP_CONTENT, FrameLayout.LayoutParams.MATCH_PARENT),
        )
        predictionBar.addView(predScroll, LayoutParams(0, LayoutParams.MATCH_PARENT, 1f))
        content.addView(predictionBar, matchFrame())

        // Incoming PC clipboard 15-second paste pill (never overwrites Android system clipboard).
        clipPillBar.orientation = HORIZONTAL
        clipPillBar.gravity = Gravity.CENTER_VERTICAL
        clipPillBar.setPadding(dpi(10f), 0, 0, 0)
        clipPillChip.setTextSize(TypedValue.COMPLEX_UNIT_DIP, 13f)
        clipPillChip.gravity = Gravity.CENTER_VERTICAL
        clipPillChip.isSingleLine = true
        clipPillChip.ellipsize = TextUtils.TruncateAt.END
        clipPillChip.setPadding(dpi(12f), 0, dpi(12f), 0)
        clipPillChip.isClickable = true
        clipPillChip.isFocusable = true
        clipPillChip.contentDescription = "点按粘贴来自电脑的剪贴板"
        clipPillChip.setOnClickListener { listener.onClipboardPillPaste() }
        clipPillBar.addView(clipPillChip, LayoutParams(0, dpi(32f), 1f))
        clipPillDismiss.text = "✕"
        clipPillDismiss.setTextSize(TypedValue.COMPLEX_UNIT_DIP, 15f)
        clipPillDismiss.gravity = Gravity.CENTER
        clipPillDismiss.contentDescription = "关闭粘贴胶囊"
        clipPillDismiss.isClickable = true
        clipPillDismiss.isFocusable = true
        clipPillDismiss.setOnClickListener { listener.onClipboardPillDismiss() }
        clipPillBar.addView(clipPillDismiss, LayoutParams(dpi(42f), LayoutParams.MATCH_PARENT))
        content.addView(clipPillBar, matchFrame())

        // Password privacy pill.
        privacyPill.setTextSize(TypedValue.COMPLEX_UNIT_DIP, 13f)
        privacyPill.gravity = Gravity.CENTER
        privacyPill.setPadding(dpi(14f), 0, dpi(14f), 0)
        privacyPill.compoundDrawablePadding = dpi(6f)
        privacyPill.text = "隐私本地 · 已物理断网"
        privacy.addView(
            privacyPill,
            FrameLayout.LayoutParams(FrameLayout.LayoutParams.WRAP_CONTENT, dpi(30f), Gravity.CENTER),
        )
        content.addView(privacy, matchFrame())

        // Symbol category tabs, with ☰ for all categories at the right end.
        tabsBar.orientation = HORIZONTAL
        tabsScroll.isHorizontalScrollBarEnabled = false
        tabsScroll.overScrollMode = OVER_SCROLL_NEVER
        tabsRow.orientation = HORIZONTAL
        tabsRow.gravity = Gravity.CENTER_VERTICAL
        tabsScroll.addView(tabsRow, FrameLayout.LayoutParams(FrameLayout.LayoutParams.WRAP_CONTENT, FrameLayout.LayoutParams.MATCH_PARENT))
        tabsBar.addView(tabsScroll, LayoutParams(0, LayoutParams.MATCH_PARENT, 1f))
        tabsBar.addView(tabsDivider, LayoutParams(dpi(1f), LayoutParams.MATCH_PARENT))
        styleIconButton(allButton, "全部分类")
        allButton.setOnClickListener { listener.onSymbolPicker() }
        tabsBar.addView(allButton, LayoutParams(dpi(44f), LayoutParams.MATCH_PARENT))
        styleIconButton(searchButton, "搜索表情")
        searchButton.setOnClickListener { listener.onEmojiSearch() }
        tabsBar.addView(searchButton, LayoutParams(dpi(44f), LayoutParams.MATCH_PARENT))
        content.addView(tabsBar, matchFrame())

        // 全部分区: 码位 U+2192 · → · its name · 插入 · ☰
        code.orientation = HORIZONTAL
        code.gravity = Gravity.CENTER_VERTICAL
        code.setPadding(dpi(10f), 0, 0, 0)
        codeChip.orientation = HORIZONTAL
        codeChip.gravity = Gravity.CENTER_VERTICAL
        codeChip.setPadding(dpi(10f), 0, dpi(10f), 0)
        codeChip.isClickable = true
        codeChip.contentDescription = "输入码位"
        codeChip.setOnClickListener { listener.onCodeChip() }
        codeLabel.setTextSize(TypedValue.COMPLEX_UNIT_DIP, 12f)
        codeLabel.text = "码位"
        codeValue.setTextSize(TypedValue.COMPLEX_UNIT_DIP, 14f)
        codeValue.typeface = Typeface.MONOSPACE
        codeChip.addView(codeLabel, LayoutParams(LayoutParams.WRAP_CONTENT, LayoutParams.WRAP_CONTENT))
        codeChip.addView(codeValue, LayoutParams(LayoutParams.WRAP_CONTENT, LayoutParams.WRAP_CONTENT).apply { marginStart = dpi(6f) })
        code.addView(codeChip, LayoutParams(LayoutParams.WRAP_CONTENT, dpi(32f)))
        codeGlyph.setTextSize(TypedValue.COMPLEX_UNIT_DIP, 24f)
        codeGlyph.isSingleLine = true
        codeGlyph.gravity = Gravity.CENTER
        code.addView(codeGlyph, LayoutParams(LayoutParams.WRAP_CONTENT, LayoutParams.WRAP_CONTENT).apply { marginStart = dpi(8f) })
        codeName.setTextSize(TypedValue.COMPLEX_UNIT_DIP, 11f)
        codeName.isSingleLine = true
        codeName.ellipsize = TextUtils.TruncateAt.END
        code.addView(codeName, LayoutParams(0, LayoutParams.WRAP_CONTENT, 1f).apply { marginStart = dpi(8f) })
        codeInsert.setTextSize(TypedValue.COMPLEX_UNIT_DIP, 13f)
        codeInsert.text = "插入"
        codeInsert.gravity = Gravity.CENTER
        codeInsert.setPadding(dpi(12f), 0, dpi(12f), 0)
        codeInsert.setOnClickListener { listener.onCodeInsert() }
        code.addView(codeInsert, LayoutParams(LayoutParams.WRAP_CONTENT, dpi(30f)).apply { marginStart = dpi(8f); marginEnd = dpi(8f) })
        code.addView(codeDivider, LayoutParams(dpi(1f), LayoutParams.MATCH_PARENT))
        styleIconButton(codeAll, "全部分类")
        codeAll.setOnClickListener { listener.onSymbolPicker() }
        code.addView(codeAll, LayoutParams(dpi(44f), LayoutParams.MATCH_PARENT))
        content.addView(code, matchFrame())

        render()
    }

    private fun matchFrame() = FrameLayout.LayoutParams(FrameLayout.LayoutParams.MATCH_PARENT, FrameLayout.LayoutParams.MATCH_PARENT)

    /** Landscape: one 40 dp line instead of the two-line 52 dp strip. */
    fun setCompact(value: Boolean) {
        if (value == compact) return
        compact = value
        content.layoutParams = content.layoutParams.apply { height = dpi(if (compact) 39f else 51f) }
        arrangeComposing()
        render()
    }

    /**
     * Portrait: pinyin and the status pill on a 20 dp line above the candidates.
     * Landscape: pinyin, candidates and the pill along one line.
     */
    private fun arrangeComposing() {
        for (group in listOf<ViewGroup>(composing, composingColumn, composingLine)) group.removeAllViews()
        if (compact) {
            lockedScroll.maxWidthFraction = 0.22f
            t9PillScroll.maxWidthFraction = COMPACT_T9_PILL_MAX_WIDTH_FRACTION
            lockedRow.setPadding(dpi(6f), 0, 0, 0)
            t9PillRow.setPadding(dpi(4f), 0, dpi(2f), 0)
            pinyinView.setPadding(dpi(8f), 0, dpi(4f), 0)
            pinyinView.maxWidth = dpi(240f)
            composing.addView(lockedScroll, LayoutParams(LayoutParams.WRAP_CONTENT, LayoutParams.MATCH_PARENT))
            composing.addView(t9PillScroll, LayoutParams(LayoutParams.WRAP_CONTENT, LayoutParams.MATCH_PARENT))
            composing.addView(pinyinView, LayoutParams(LayoutParams.WRAP_CONTENT, LayoutParams.WRAP_CONTENT))
            composing.addView(candScroll, LayoutParams(0, LayoutParams.MATCH_PARENT, 1f))
            composing.addView(pill, LayoutParams(LayoutParams.WRAP_CONTENT, dpi(20f)).apply { marginStart = dpi(4f); marginEnd = dpi(8f) })
        } else {
            lockedScroll.maxWidthFraction = 0.42f
            t9PillScroll.maxWidthFraction = 1f
            lockedRow.setPadding(0, 0, 0, 0)
            t9PillRow.setPadding(0, 0, dpi(4f), 0)
            pinyinView.setPadding(0, 0, 0, 0)
            pinyinView.maxWidth = Int.MAX_VALUE
            // Same left edge as the first candidate's text: 6 dp row padding + 10 dp chip padding.
            composingLine.setPadding(dpi(10f), dpi(2f), dpi(6f), 0)
            composingLine.addView(lockedScroll, LayoutParams(LayoutParams.WRAP_CONTENT, LayoutParams.MATCH_PARENT))
            composingLine.addView(t9PillScroll, LayoutParams(0, LayoutParams.MATCH_PARENT, 1f))
            composingLine.addView(pinyinView, LayoutParams(0, LayoutParams.WRAP_CONTENT, 1f))
            composingLine.addView(pill, LayoutParams(LayoutParams.WRAP_CONTENT, dpi(18f)).apply { marginStart = dpi(6f) })
            composingColumn.addView(composingLine, LayoutParams(LayoutParams.MATCH_PARENT, dpi(22f)))
            composingColumn.addView(candScroll, LayoutParams(LayoutParams.MATCH_PARENT, 0, 1f))
            composing.addView(composingColumn, LayoutParams(0, LayoutParams.MATCH_PARENT, 1f))
        }
        composing.addView(expandDivider, LayoutParams(dpi(1f), LayoutParams.MATCH_PARENT))
        composing.addView(expandButton, LayoutParams(dpi(44f), LayoutParams.MATCH_PARENT))
    }

    fun applyTheme(t: KeyboardTheme) {
        theme = t
        setBackgroundColor(t.board)
        divider.setBackgroundColor(t.sep)
        expandDivider.setBackgroundColor(t.sep)
        headDivider.setBackgroundColor(t.sep)
        predDivider.setBackgroundColor(t.sep)
        tabsDivider.setBackgroundColor(t.sep)
        codeDivider.setBackgroundColor(t.sep)
        predDismiss.setTextColor(t.icon)
        clipPillDismiss.setTextColor(t.icon)
        clipPillChip.setTextColor(t.pillText)
        clipPillChip.background = pillDrawable(t.pillBg, 16f)
        for ((view, res, _) in tools) {
            view.setImageDrawable(tinted(res, t.icon))
            view.background = subtleRipple(12f)
        }
        expandButton.setImageDrawable(tinted(R.drawable.ic_chevron_down, t.icon))
        expandButton.background = subtleRipple(0f)
        collapseButton.setImageDrawable(tinted(R.drawable.ic_chevron_up, t.icon))
        collapseButton.background = subtleRipple(0f)
        allButton.setImageDrawable(tinted(R.drawable.ic_grid, t.icon))
        searchButton.setImageDrawable(tinted(R.drawable.ic_search, t.icon))
        searchButton.background = subtleRipple(0f)
        codeAll.setImageDrawable(tinted(R.drawable.ic_grid, t.icon))
        codeAll.background = subtleRipple(0f)
        pinyinView.setTextColor(t.preedit)
        t9TrailingView.setTextColor(t.muted)
        headPinyin.setTextColor(t.preedit)
        headTrailingView.setTextColor(t.muted)
        privacyPill.setTextColor(t.icon)
        privacyPill.background = pillDrawable(if (t.borderAllKeys) t.key else t.fn, 15f)
        val shield = tinted(R.drawable.ic_shield_lock, t.icon).apply { setBounds(0, 0, dpi(16f), dpi(16f)) }
        privacyPill.setCompoundDrawablesRelative(shield, null, null, null)
        codeChip.background = GradientDrawable().apply {
            setColor(t.key)
            cornerRadius = dp(16f)
            setStroke(dpi(if (t.borderAllKeys) t.keyBorderWidthDp else 1f), if (t.borderAllKeys) (t.keyBorder ?: t.sep) else t.sep)
        }
        codeLabel.setTextColor(t.muted)
        codeValue.setTextColor(t.text)
        codeGlyph.setTextColor(t.text)
        codeName.setTextColor(t.muted)
        codeInsert.setTextColor(t.accentText)
        codeInsert.background = pillDrawable(t.accent, t.pillRadiusDp)
        statusCaches.clear()
        lastRenderedCandTheme = null
        lastRenderedLockedTheme = null
        lastRenderedPillsTheme = null
        tabViews.clear()
        render()
    }

    fun showToolbar(
        status: LinkStatus,
        halfPunctuation: Boolean,
        zhT9Layout: Boolean? = null,
        traditionalOutput: Boolean = false,
        activeToolAction: ToolbarAction? = null,
    ) {
        mode = Mode.TOOLBAR
        link = status
        halfPunct = halfPunctuation
        zhT9 = zhT9Layout
        traditional = traditionalOutput
        activeTool = activeToolAction
        render()
    }

    /** Shows [text] in the toolbar's status chip for a moment (e.g. skin picked or reconnect reason). */
    fun flashStatus(text: String) {
        flash = text
        removeCallbacks(clearFlash)
        postDelayed(clearFlash, 2500L)
        render()
    }

    /**
     * Shows composing bar. [resetScroll] must be `true` on user keystrokes/backspaces/syllable locks
     * and `false` on asynchronous PC reranks so a horizontally scrolled candidate strip never snaps back to 0.
     */
    fun showComposing(
        pinyinText: String,
        items: List<Candidate>,
        status: LinkStatus,
        resetScroll: Boolean = true,
        lockedSyllables: List<String> = emptyList(),
        syllablePills: List<T9SyllablePill> = emptyList(),
        trailingDigitsText: String = "",
    ) {
        val modeChanged = mode != Mode.COMPOSING
        mode = Mode.COMPOSING
        pinyin = pinyinText
        lockedT9Syllables = lockedSyllables
        t9Pills = syllablePills
        t9TrailingText = trailingDigitsText
        link = status
        candidates = items
        render()
        if (modeChanged || resetScroll) {
            candScroll.scrollToStartProgrammatically()
        }
    }

    /**
     * Immediately updates the optimistic pinyin display, locked T9 chips, and status badge on a
     * keystroke without rebuilding or flashing stale candidate chips while Rust decode is in flight.
     */
    fun updateComposingPreedit(
        pinyinText: String,
        status: LinkStatus,
        lockedSyllables: List<String> = emptyList(),
        syllablePills: List<T9SyllablePill> = emptyList(),
        trailingDigitsText: String = "",
    ) {
        pinyin = pinyinText
        lockedT9Syllables = lockedSyllables
        t9Pills = syllablePills
        t9TrailingText = trailingDigitsText
        link = status
        if (mode != Mode.COMPOSING) {
            mode = Mode.COMPOSING
            candidates = emptyList()
            render()
            candScroll.scrollToStartProgrammatically()
            return
        }
        renderLockedT9Chips(lockedScroll, lockedRow, lockedChips, checkCache = true)
        renderT9SyllablePills(
            isExpandedHead = false,
            pillScroll = t9PillScroll,
            pillRow = t9PillRow,
            trailingView = t9TrailingView,
            fallbackPinyinView = pinyinView,
            cache = composingPillChips,
        )
        val displayText = stripLockedPrefix(pinyin, lockedT9Syllables)
        if (pinyinView.text != displayText) pinyinView.text = displayText
        setStatus(pill, 9f)
    }

    fun showExpandedHead(
        pinyinText: String,
        status: LinkStatus,
        ruby: Boolean,
        lockedSyllables: List<String> = emptyList(),
        syllablePills: List<T9SyllablePill> = emptyList(),
        trailingDigitsText: String = "",
    ) {
        mode = Mode.HEAD
        pinyin = pinyinText
        lockedT9Syllables = lockedSyllables
        t9Pills = syllablePills
        t9TrailingText = trailingDigitsText
        link = status
        rubyOn = ruby
        render()
    }

    fun showPredictions(items: List<Candidate>) {
        val fresh = mode != Mode.PREDICTION || items != predictions
        mode = Mode.PREDICTION
        predictions = items
        render()
        if (fresh) predScroll.scrollTo(0, 0)
    }

    fun showClipboardPill(label: String) {
        mode = Mode.CLIPBOARD_PILL
        clipboardPillText = label
        render()
    }

    fun showPrivacy() {
        mode = Mode.PRIVACY
        render()
    }

    /** Text tabs (颜文字, 符号); [withAll] adds ☰, highlighted when [allOpen]. */
    fun showSymbolTabs(names: List<String>, selected: Int, withAll: Boolean, allOpen: Boolean) {
        val rebuild = mode != Mode.TABS || names != tabs
        val moved = selected != selectedTab
        mode = Mode.TABS
        if (rebuild) tabViews.clear()
        tabs = names
        selectedTab = selected
        showAll = withAll
        allActive = allOpen
        render()
        if (moved && !rebuild) revealTab(selected)
    }

    /** Emoji group icons; the first tab is 最近 (drawn as a clock). */
    fun showEmojiTabs(icons: List<String>, selected: Int) {
        val rebuild = mode != Mode.EMOJI_TABS || icons != tabs
        val moved = selected != selectedTab
        mode = Mode.EMOJI_TABS
        if (rebuild) tabViews.clear()
        tabs = icons
        selectedTab = selected
        showAll = false
        allActive = false
        render()
        if (moved && !rebuild) revealTab(selected)
    }

    /** Moves the tab highlight without rebuilding the strip, scrolling the tab into view. */
    fun selectTab(index: Int) {
        if (mode != Mode.TABS && mode != Mode.EMOJI_TABS) return
        if (index == selectedTab) return
        selectedTab = index
        styleTabs()
        revealTab(index)
    }

    /** The 全部分区 bar: [codeText] (U+2192), the character itself and its name. */
    fun showCodeInfo(codeText: String, glyph: String, name: String, editing: Boolean, canInsert: Boolean) {
        mode = Mode.CODE
        codeValue.text = codeText
        codeGlyph.text = glyph
        codeName.text = name
        codeInsert.alpha = if (canInsert) 1f else 0.4f
        codeInsert.isEnabled = canInsert
        codeChip.background = GradientDrawable().apply {
            setColor(theme.key)
            cornerRadius = dp(16f)
            setStroke(dpi(if (editing) 2f else 1f), if (editing) theme.accent else theme.sep)
        }
        render()
    }

    private fun render() {
        if (mode != Mode.COMPOSING) {
            candScroll.resetInteractionState()
        }
        toolbar.visibility = if (mode == Mode.TOOLBAR) VISIBLE else GONE
        composing.visibility = if (mode == Mode.COMPOSING) VISIBLE else GONE
        head.visibility = if (mode == Mode.HEAD) VISIBLE else GONE
        predictionBar.visibility = if (mode == Mode.PREDICTION) VISIBLE else GONE
        clipPillBar.visibility = if (mode == Mode.CLIPBOARD_PILL) VISIBLE else GONE
        privacy.visibility = if (mode == Mode.PRIVACY) VISIBLE else GONE
        tabsBar.visibility = if (mode == Mode.TABS || mode == Mode.EMOJI_TABS) VISIBLE else GONE
        code.visibility = if (mode == Mode.CODE) VISIBLE else GONE
        when (mode) {
            Mode.TOOLBAR -> {
                setStatus(chip, 13f, overrideText = flash)
                val pastel = theme.pastel
                val vInset = dpi(if (compact) 6f else 11f)
                for ((view, res, action) in tools) {
                    val active = action == activeTool
                    if (active) {
                        val activeFill = pastel?.skyBg ?: theme.pillBg
                        val activeFg = pastel?.skyFg ?: theme.pillText
                        view.setImageDrawable(tinted(res, activeFg))
                        view.background = InsetDrawable(
                            pillDrawable(activeFill, theme.pillRadiusDp),
                            dpi(2f),
                            vInset,
                            dpi(2f),
                            vInset,
                        )
                    } else {
                        view.setImageDrawable(tinted(res, theme.icon))
                        view.background = subtleRipple(10f)
                    }
                }
                if (zhT9 == null) {
                    scriptBox.visibility = GONE
                    layoutBox.visibility = GONE
                } else {
                    scriptBox.visibility = VISIBLE
                    scriptPill.text = if (traditional) "繁" else "简"
                    if (pastel != null) {
                        scriptPill.setTextColor(if (traditional) pastel.apricotFg else theme.text)
                        scriptPill.background = pillDrawable(if (traditional) pastel.apricotBg else theme.key, theme.pillRadiusDp)
                    } else {
                        scriptPill.setTextColor(if (traditional) theme.pillText else theme.icon)
                        scriptPill.background = if (traditional) rounded(theme.pillBg, theme.pillRadiusDp) else null
                    }
                    val isT9 = zhT9 == true
                    layoutBox.visibility = VISIBLE
                    layoutPill.text = if (isT9) "9键" else "26"
                    if (pastel != null) {
                        layoutPill.setTextColor(pastel.sageFg)
                        layoutPill.background = pillDrawable(pastel.sageBg, theme.pillRadiusDp)
                    } else {
                        layoutPill.setTextColor(if (isT9) theme.pillText else theme.icon)
                        layoutPill.background = if (isT9) rounded(theme.pillBg, theme.pillRadiusDp) else null
                    }
                }
                punctPill.text = if (halfPunct) ",." else "，。"
                if (pastel != null) {
                    punctPill.setTextColor(if (halfPunct) pastel.skyFg else theme.text)
                    punctPill.background = pillDrawable(if (halfPunct) pastel.skyBg else theme.key, theme.pillRadiusDp)
                } else {
                    punctPill.setTextColor(if (halfPunct) theme.pillText else theme.icon)
                    punctPill.background = if (halfPunct) rounded(theme.pillBg, theme.pillRadiusDp) else null
                }
            }
            Mode.COMPOSING -> {
                renderLockedT9Chips(lockedScroll, lockedRow, lockedChips, checkCache = true)
                renderT9SyllablePills(
                    isExpandedHead = false,
                    pillScroll = t9PillScroll,
                    pillRow = t9PillRow,
                    trailingView = t9TrailingView,
                    fallbackPinyinView = pinyinView,
                    cache = composingPillChips,
                )
                val displayText = stripLockedPrefix(pinyin, lockedT9Syllables)
                if (pinyinView.text != displayText) pinyinView.text = displayText
                setStatus(pill, 9f)
                renderCandidates()
            }
            Mode.HEAD -> {
                renderLockedT9Chips(headLockedScroll, headLockedRow, headLockedChips, checkCache = false)
                renderT9SyllablePills(
                    isExpandedHead = true,
                    pillScroll = headPillScroll,
                    pillRow = headPillRow,
                    trailingView = headTrailingView,
                    fallbackPinyinView = headPinyin,
                    cache = headPillChips,
                )
                val headDisplay = stripLockedPrefix(pinyin, lockedT9Syllables)
                if (headPinyin.text != headDisplay) headPinyin.text = headDisplay
                setStatus(headPill, 10f)
                // Always keep compact PC status visible alongside the 注音 toggle even on 320dp screens.
                headPill.visibility = VISIBLE
                rubyPill.text = "注音"
                val pastel = theme.pastel
                if (pastel != null) {
                    rubyPill.setTextColor(if (rubyOn) pastel.skyFg else theme.text)
                    rubyPill.background = pillDrawable(if (rubyOn) pastel.skyBg else theme.key, 12f)
                } else {
                    rubyPill.setTextColor(if (rubyOn) theme.pillText else theme.icon)
                    rubyPill.background = rounded(if (rubyOn) theme.pillBg else theme.fn, 12f)
                }
            }
            Mode.PREDICTION -> renderPredictions()
            Mode.CLIPBOARD_PILL -> {
                clipPillChip.text = clipboardPillText
            }
            Mode.PRIVACY -> Unit
            Mode.TABS, Mode.EMOJI_TABS -> renderTabs()
            Mode.CODE -> Unit
        }
    }

    private fun setStatus(view: TextView, radiusDp: Float, overrideText: String? = null) {
        val label = overrideText ?: if (view === chip) link.text else link.compactText
        val clickable = view === chip && overrideText == null && link.clickable
        val desc = if (overrideText != null) overrideText else link.contentDescription
        val key = StatusCache(label, link.tone, clickable, desc, theme.borderAllKeys, theme, radiusDp)
        if (statusCaches[view] == key) return
        statusCaches[view] = key
        view.text = label
        view.contentDescription = desc
        view.isClickable = clickable
        view.isFocusable = clickable
        view.isLongClickable = view === chip
        if (view === chip) {
            chipSlot.contentDescription = desc
            chipSlot.isClickable = clickable
            chipSlot.isLongClickable = true
        }
        view.setTextColor(if (theme.borderAllKeys) theme.text else theme.icon)
        val basePill = pillDrawable(if (theme.borderAllKeys) theme.key else theme.fn, radiusDp)
        view.background = if (clickable) {
            val rippleColor = if (theme.dark) 0x26FFFFFF else 0x1818181B
            val mask = GradientDrawable().apply {
                setColor(Color.WHITE)
                cornerRadius = dp(radiusDp)
            }
            RippleDrawable(ColorStateList.valueOf(rippleColor), basePill, mask)
        } else {
            basePill
        }
        val dotColor = when (link.tone) {
            Tone.OK -> theme.ok
            Tone.WARN -> theme.warn
            Tone.OFF -> theme.off
        }
        val dot = GradientDrawable().apply {
            shape = GradientDrawable.OVAL
            setColor(dotColor)
            setSize(dpi(6f), dpi(6f))
        }
        view.setCompoundDrawablesRelativeWithIntrinsicBounds(dot, null, null, null)
        centerStatusContent(view, label)
    }

    /**
     * The composing pills keep a minimum width so a changing latency does not shift the pinyin.
     * Splits the leftover space evenly, because the dot always sticks to the start padding.
     */
    private fun centerStatusContent(view: TextView, label: String) {
        val basePad = when (view) {
            pill -> dpi(7f)
            headPill -> dpi(8f)
            else -> return
        }
        val content = dpi(6f) + view.compoundDrawablePadding + view.paint.measureText(label)
        val pad = ((view.minWidth - content) / 2f).toInt().coerceAtLeast(basePad)
        view.setPaddingRelative(pad, 0, pad, 0)
    }

    private fun stripLockedPrefix(fullPinyin: String, locked: List<String>): String {
        if (locked.isEmpty() || fullPinyin.isEmpty()) return fullPinyin
        val head = locked.joinToString("'")
        return when {
            fullPinyin == head -> ""
            fullPinyin.startsWith("$head'") -> fullPinyin.substring(head.length + 1)
            else -> fullPinyin
        }
    }

    private fun renderLockedT9Chips(
        scrollView: HorizontalScrollView,
        row: LinearLayout,
        chips: ArrayList<TextView>,
        checkCache: Boolean,
    ) {
        if (checkCache && lockedT9Syllables == lastRenderedLocked && theme === lastRenderedLockedTheme) return
        if (checkCache) {
            lastRenderedLocked = lockedT9Syllables
            lastRenderedLockedTheme = theme
        }
        if (lockedT9Syllables.isEmpty()) {
            scrollView.visibility = GONE
            for (tv in chips) {
                tv.visibility = GONE
                tv.setOnClickListener(null)
            }
            return
        }
        scrollView.visibility = VISIBLE
        val pastel = theme.pastel
        val chipBg = pastel?.skyBg ?: theme.pillBg
        val chipFg = pastel?.skyFg ?: theme.pillText
        val chipHeight = if (scrollView === headLockedScroll) dpi(22f) else dpi(18f)
        val count = minOf(lockedT9Syllables.size, MAX_LOCKED_CHIPS)
        for (i in 0 until count) {
            val tv = if (i < chips.size) {
                chips[i]
            } else {
                TextView(context).apply {
                    gravity = Gravity.CENTER
                    isSingleLine = true
                    includeFontPadding = false
                    setTextSize(TypedValue.COMPLEX_UNIT_DIP, 11.5f)
                    typeface = Typeface.create("sans-serif-medium", Typeface.NORMAL)
                    chips += this
                    row.addView(
                        this,
                        LayoutParams(LayoutParams.WRAP_CONTENT, chipHeight).apply { marginEnd = dpi(4f) },
                    )
                }
            }
            val syl = lockedT9Syllables[i]
            tv.visibility = VISIBLE
            tv.setPadding(dpi(6f), 0, dpi(5f), 0)
            tv.setTextColor(chipFg)
            tv.background = pillDrawable(chipBg, 6f)
            tv.text = "$syl ×"
            tv.contentDescription = "取消锁定 $syl"
            tv.setOnClickListener { listener.onUnlockT9Syllable(i) }
        }
        for (i in count until chips.size) {
            chips[i].visibility = GONE
            chips[i].setOnClickListener(null)
        }
        scrollView.post { scrollView.fullScroll(View.FOCUS_RIGHT) }
    }

    private fun renderT9SyllablePills(
        isExpandedHead: Boolean,
        pillScroll: HorizontalScrollView,
        pillRow: LinearLayout,
        trailingView: TextView,
        fallbackPinyinView: TextView,
        cache: ArrayList<TextView>,
    ) {
        if (t9Pills.isEmpty()) {
            lastRenderedPills = emptyList()
            lastRenderedTrailing = ""
            lastRenderedPillsMode = null
            pillScroll.visibility = GONE
            fallbackPinyinView.visibility = VISIBLE
            for (tv in cache) {
                tv.visibility = GONE
                tv.setOnClickListener(null)
            }
            trailingView.visibility = GONE
            return
        }
        pillScroll.visibility = VISIBLE
        fallbackPinyinView.visibility = GONE
        if (t9Pills == lastRenderedPills &&
            t9TrailingText == lastRenderedTrailing &&
            theme === lastRenderedPillsTheme &&
            mode == lastRenderedPillsMode
        ) {
            return
        }
        lastRenderedPills = t9Pills
        lastRenderedTrailing = t9TrailingText
        lastRenderedPillsTheme = theme
        lastRenderedPillsMode = mode

        val t = theme
        val pastel = t.pastel
        val chipH = dpi(if (isExpandedHead) 24f else 19f)
        val textDp = if (isExpandedHead) 12f else 11.5f
        val radiusDp = 7f
        val count = minOf(t9Pills.size, MAX_T9_PILLS)
        for (i in 0 until count) {
            val pillData = t9Pills[i]
            val tv = if (i < cache.size) {
                cache[i]
            } else {
                TextView(context).apply {
                    gravity = Gravity.CENTER
                    isSingleLine = true
                    includeFontPadding = false
                    cache += this
                    // Insert before trailingView (last child of pillRow).
                    val insertAt = (pillRow.childCount - 1).coerceAtLeast(0)
                    pillRow.addView(
                        this,
                        insertAt,
                        LayoutParams(LayoutParams.WRAP_CONTENT, chipH).apply { marginEnd = dpi(4f) },
                    )
                }
            }
            tv.visibility = VISIBLE
            tv.setTextSize(TypedValue.COMPLEX_UNIT_DIP, textDp)
            tv.setPadding(dpi(6f), 0, dpi(6f), 0)
            val lp = tv.layoutParams
            if (lp.height != chipH) {
                lp.height = chipH
                tv.layoutParams = lp
            }
            when {
                pillData.isLocked -> {
                    val bg = pastel?.sageBg ?: if (t.dark) 0xFF485E3B.toInt() else 0xFFD8EBD0.toInt()
                    val stroke = if (pastel != null && !t.dark) (t.keyBorder ?: 0xFF4D8A3E.toInt()) else if (t.dark) 0xFF86B36E.toInt() else 0xFF4D8A3E.toInt()
                    val fg = pastel?.sageFg ?: if (t.dark) 0xFFE8F7DC.toInt() else 0xFF1E3D16.toInt()
                    tv.text = "${pillData.syllable} ×"
                    tv.typeface = Typeface.create("sans-serif-medium", Typeface.BOLD)
                    tv.setTextColor(fg)
                    tv.background = GradientDrawable().apply {
                        setColor(bg)
                        cornerRadius = dp(radiusDp)
                        setStroke(dpi(1.4f), stroke)
                    }
                    tv.contentDescription = "解除第${pillData.slotOrdinal}音 ${pillData.syllable} 锁定"
                }
                pillData.isFocused -> {
                    val bg = pastel?.skyBg ?: if (t.dark) 0xFF3A5E7A.toInt() else t.pillBg
                    val stroke = if (pastel != null && !t.dark) (t.keyBorder ?: 0xFF3D7EA6.toInt()) else if (t.dark) 0xFF7BB5DF.toInt() else t.accent
                    val fg = pastel?.skyFg ?: if (t.dark) 0xFFECF7FF.toInt() else t.pillText
                    tv.text = if (pillData.isAmbiguous) "${pillData.syllable}▾" else pillData.syllable
                    tv.typeface = Typeface.create("sans-serif-medium", Typeface.BOLD)
                    tv.setTextColor(fg)
                    tv.background = GradientDrawable().apply {
                        setColor(bg)
                        cornerRadius = dp(radiusDp)
                        setStroke(dpi(1.2f), stroke)
                    }
                    tv.contentDescription = "第${pillData.slotOrdinal}音 ${pillData.syllable}，正在筛选"
                }
                pillData.isAmbiguous -> {
                    val bg = if (t.dark) 0xFF253342.toInt() else 0xFFE4EFF9.toInt()
                    val stroke = if (t.dark) 0xFF3A5E7A.toInt() else 0xFF7FAAD0.toInt()
                    val fg = if (t.dark) 0xFFB8DCF7.toInt() else 0xFF1E466E.toInt()
                    tv.text = "${pillData.syllable}▾"
                    tv.typeface = Typeface.create("sans-serif-medium", Typeface.BOLD)
                    tv.setTextColor(fg)
                    tv.background = GradientDrawable().apply {
                        setColor(bg)
                        cornerRadius = dp(radiusDp)
                        setStroke(dpi(1f), stroke)
                    }
                    tv.contentDescription = "点击筛选第${pillData.slotOrdinal}音 ${pillData.syllable}"
                }
                else -> {
                    tv.text = pillData.syllable
                    tv.typeface = Typeface.create("sans-serif-medium", Typeface.NORMAL)
                    tv.setTextColor(t.muted)
                    tv.background = GradientDrawable().apply {
                        setColor(if (t.borderAllKeys) t.key else t.fn)
                        cornerRadius = dp(radiusDp)
                        if (t.borderAllKeys && t.keyBorder != null) {
                            setStroke(dpi(1f), t.sep)
                        }
                    }
                    tv.contentDescription = "第${pillData.slotOrdinal}音 ${pillData.syllable}"
                }
            }
            tv.setOnClickListener { listener.onT9SyllablePillClick(pillData) }
        }
        for (i in count until cache.size) {
            cache[i].visibility = GONE
            cache[i].setOnClickListener(null)
        }
        if (t9TrailingText.isNotEmpty()) {
            trailingView.text = t9TrailingText
            trailingView.visibility = VISIBLE
        } else {
            trailingView.visibility = GONE
        }
    }

    private fun renderCandidates() {
        if (candidates == lastRenderedCandidates && theme === lastRenderedCandTheme) return
        lastRenderedCandidates = candidates
        lastRenderedCandTheme = theme
        val count = minOf(candidates.size, MAX_CACHED_CHIPS)
        val t = theme
        for (i in 0 until count) {
            val tv = if (i < candChips.size) {
                candChips[i]
            } else {
                TextView(context).apply {
                    gravity = Gravity.CENTER
                    isSingleLine = true
                    candChips += this
                    candRow.addView(
                        this,
                        LayoutParams(LayoutParams.WRAP_CONTENT, dpi(if (t.borderAllKeys) 26f else 28f)).apply {
                            marginEnd = dpi(if (t.borderAllKeys) 5f else 2f)
                        },
                    )
                }
            }
            tv.visibility = VISIBLE
            bindCandidateChip(tv, i, candidates[i], isFirst = i == 0, t = t)
        }
        for (i in count until candChips.size) {
            candChips[i].visibility = GONE
            candChips[i].setOnClickListener(null)
        }
    }

    /** Explicitly overwrites every visual & interaction attribute so recycled chips never leak state. */
    private fun bindCandidateChip(
        tv: TextView,
        index: Int,
        item: Candidate,
        isFirst: Boolean,
        t: KeyboardTheme,
    ) {
        val outlined = t.borderAllKeys
        tv.typeface = if (item.emoji) EmojiFont.typeface else Typeface.DEFAULT
        tv.setTextSize(TypedValue.COMPLEX_UNIT_DIP, if (outlined) 16f else 18f)
        val textColor = when {
            isFirst -> t.pillText
            item.isTailCompletion -> t.muted
            else -> t.text
        }
        tv.setTextColor(textColor)
        tv.alpha = if (!isFirst && item.isTailCompletion) 0.85f else 1f
        tv.setPadding(dpi(10f), 0, dpi(10f), 0)
        tv.background = when {
            isFirst -> pillDrawable(t.pillBg, t.pillRadiusDp)
            outlined && item.isTailCompletion -> pillDrawable(t.fn, t.pillRadiusDp)
            outlined -> pillDrawable(t.key, t.pillRadiusDp)
            else -> null
        }
        tv.text = withPcTag(item, if (isFirst) t.pillText else t.preedit, tv.textSize)
        val pickIndex = resolveCandidateSourceIndex(item, index)
        tv.setOnClickListener { listener.onCandidatePicked(pickIndex) }
        val targetH = dpi(if (outlined) 26f else 28f)
        val targetMarginEnd = dpi(if (outlined) 5f else 2f)
        val lp = (tv.layoutParams as? LayoutParams) ?: LayoutParams(LayoutParams.WRAP_CONTENT, targetH)
        if (lp.height != targetH || lp.marginEnd != targetMarginEnd) {
            lp.height = targetH
            lp.marginEnd = targetMarginEnd
            tv.layoutParams = lp
        }
    }

    private fun renderPredictions() {
        predRow.removeAllViews()
        for ((i, c) in predictions.withIndex()) {
            val tv = TextView(context)
            tv.setTextSize(TypedValue.COMPLEX_UNIT_DIP, 17f)
            tv.gravity = Gravity.CENTER
            tv.isSingleLine = true
            tv.setPadding(dpi(11f), 0, dpi(11f), 0)
            // Deliberately NO highlight pill on item 0: Space inserts a literal space instead of committing.
            tv.setTextColor(theme.text)
            tv.text = withPcTag(c, theme.preedit, tv.textSize)
            tv.setOnClickListener { listener.onPredictionPicked(i) }
            predRow.addView(tv, LayoutParams(LayoutParams.WRAP_CONTENT, dpi(32f)).apply { marginEnd = dpi(2f) })
        }
    }

    private fun renderTabs() {
        val emoji = mode == Mode.EMOJI_TABS
        tabsDivider.visibility = if (showAll || emoji) VISIBLE else GONE
        allButton.visibility = if (showAll) VISIBLE else GONE
        searchButton.visibility = if (emoji) VISIBLE else GONE
        val pastel = theme.pastel
        if (allActive) {
            val vInset = dpi(if (compact) 5f else 10f)
            allButton.setImageDrawable(tinted(R.drawable.ic_grid, pastel?.skyFg ?: theme.pillText))
            allButton.background = InsetDrawable(
                pillDrawable(pastel?.skyBg ?: theme.pillBg, theme.pillRadiusDp),
                dpi(5f),
                vInset,
                dpi(5f),
                vInset,
            )
        } else {
            allButton.setImageDrawable(tinted(R.drawable.ic_grid, theme.icon))
            allButton.background = subtleRipple(0f)
        }
        if (tabViews.isEmpty()) {
            tabsRow.removeAllViews()
            tabsRow.setPadding(dpi(if (emoji) 6f else 8f), 0, dpi(8f), 0)
            for ((i, name) in tabs.withIndex()) {
                val view: View = if (emoji && i == 0) {
                    ImageView(context).apply {
                        scaleType = ImageView.ScaleType.CENTER
                        setImageDrawable(tinted(R.drawable.ic_clock, theme.icon))
                        contentDescription = "最近"
                    }
                } else {
                    TextView(context).apply {
                        gravity = Gravity.CENTER
                        isSingleLine = true
                        includeFontPadding = false
                        text = name
                        if (emoji) {
                            setTextSize(TypedValue.COMPLEX_UNIT_DIP, 19f)
                            typeface = EmojiFont.typeface
                        } else {
                            setTextSize(TypedValue.COMPLEX_UNIT_DIP, 14f)
                            setPadding(dpi(10f), 0, dpi(10f), 0)
                        }
                    }
                }
                view.isClickable = true
                view.setOnClickListener { listener.onSymbolCategory(i) }
                val lp = if (emoji) {
                    LayoutParams(dpi(34f), dpi(34f)).apply { marginEnd = dpi(1f) }
                } else {
                    LayoutParams(LayoutParams.WRAP_CONTENT, dpi(30f)).apply { marginEnd = dpi(2f) }
                }
                tabsRow.addView(view, lp)
                tabViews += view
            }
            tabsScroll.scrollTo(0, 0)
            styleTabs()
            post { revealTab(selectedTab) }
        } else {
            styleTabs()
        }
    }

    private fun styleTabs() {
        val emoji = mode == Mode.EMOJI_TABS
        val pastel = theme.pastel
        val medium = Typeface.create("sans-serif-medium", Typeface.NORMAL)
        for ((i, view) in tabViews.withIndex()) {
            val on = i == selectedTab && !allActive
            if (emoji) {
                view.background = if (on) {
                    if (pastel != null) {
                        pillDrawable(pastel.skyBg, theme.pillRadiusDp)
                    } else {
                        GradientDrawable().apply {
                            setColor(theme.key)
                            cornerRadius = dp(theme.pillRadiusDp)
                            setStroke(dpi(1.5f), theme.accent)
                        }
                    }
                } else {
                    subtleRipple(theme.pillRadiusDp)
                }
                if (i == 0 && view is ImageView) {
                    view.setImageDrawable(tinted(R.drawable.ic_clock, if (on && pastel != null) pastel.skyFg else if (on) theme.accent else theme.icon))
                }
            } else {
                view.background = if (on) pillDrawable(theme.pillBg, theme.pillRadiusDp) else subtleRipple(theme.pillRadiusDp)
                (view as? TextView)?.apply {
                    setTextColor(if (on) theme.pillText else theme.text)
                    typeface = if (on) medium else Typeface.DEFAULT
                }
            }
        }
    }

    private fun revealTab(index: Int) {
        val view = tabViews.getOrNull(index) ?: return
        val pad = dpi(24f)
        val left = view.left - pad
        val right = view.right + pad
        val x = tabsScroll.scrollX
        val w = tabsScroll.width
        if (w <= 0) return
        when {
            left < x -> tabsScroll.smoothScrollTo(left.coerceAtLeast(0), 0)
            right > x + w -> tabsScroll.smoothScrollTo(right - w, 0)
        }
    }

    private fun withPcTag(c: Candidate, tagColor: Int, baseTextSizePx: Float): CharSequence {
        if (!c.fromPc) return c.text
        val sb = SpannableStringBuilder(c.text)
        val start = sb.length
        sb.append('⁺')
        sb.setSpan(
            AbsoluteSizeSpan(ReadableTextMetrics.pcTagTextPx(baseTextSizePx, density), false),
            start,
            sb.length,
            Spanned.SPAN_EXCLUSIVE_EXCLUSIVE,
        )
        sb.setSpan(SuperscriptSpan(), start, sb.length, Spanned.SPAN_EXCLUSIVE_EXCLUSIVE)
        sb.setSpan(ForegroundColorSpan(tagColor), start, sb.length, Spanned.SPAN_EXCLUSIVE_EXCLUSIVE)
        return sb
    }

    private fun addTool(res: Int, description: String, action: ToolbarAction) {
        val view = ImageView(context)
        styleIconButton(view, description)
        view.setOnClickListener { listener.onToolbarAction(action) }
        tools += Triple(view, res, action)
        toolbar.addView(view, LayoutParams(dpi(36f), LayoutParams.MATCH_PARENT))
    }

    private fun styleIconButton(view: ImageView, description: String) {
        view.scaleType = ImageView.ScaleType.CENTER
        view.contentDescription = description
        view.isClickable = true
        view.isFocusable = true
    }

    private fun stylePill(view: TextView, textDp: Float, padDp: Float) {
        view.setTextSize(TypedValue.COMPLEX_UNIT_DIP, textDp)
        view.gravity = Gravity.CENTER_VERTICAL
        view.isSingleLine = true
        view.includeFontPadding = false
        view.setPadding(dpi(padDp), 0, dpi(padDp), 0)
        view.compoundDrawablePadding = dpi(5f)
    }

    private fun tinted(res: Int, color: Int) = context.getDrawable(res)!!.mutate().apply { setTint(color) }

    private fun rounded(color: Int, radiusDp: Float) = GradientDrawable().apply {
        setColor(color)
        cornerRadius = dp(radiusDp)
    }

    private fun pillDrawable(color: Int, radiusDp: Float) = GradientDrawable().apply {
        setColor(color)
        cornerRadius = dp(radiusDp)
        if (theme.borderAllKeys && theme.keyBorder != null) {
            setStroke(dpi(1.2f), theme.keyBorder!!)
        }
    }

    private fun subtleRipple(radiusDp: Float): RippleDrawable {
        val rippleColor = if (theme.dark) 0x26FFFFFF else 0x1818181B
        val mask = GradientDrawable().apply {
            setColor(Color.WHITE)
            cornerRadius = dp(radiusDp)
        }
        return RippleDrawable(ColorStateList.valueOf(rippleColor), null, mask)
    }

    private inner class TrackingHorizontalScrollView(context: Context) : HorizontalScrollView(context) {
        private val scrollHandler = Handler(Looper.getMainLooper())
        private val tracker = ScrollInteractionTracker(
            scheduleDelayed = { delayMs, runnable ->
                if (delayMs <= 0L) scrollHandler.post(runnable) else scrollHandler.postDelayed(runnable, delayMs)
            },
            cancelScheduled = { runnable -> scrollHandler.removeCallbacks(runnable) },
            onInteractionEnded = { notifyCandidateStripInteractionMaybeEnded() },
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
            // Track touch lifecycle in dispatchTouchEvent rather than onInterceptTouchEvent so
            // child click handling can never swallow ACTION_UP/ACTION_CANCEL and strand `touching`.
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

    private inner class MaxWidthHorizontalScrollView(context: Context) : HorizontalScrollView(context) {
        var maxWidthFraction: Float = 0.45f

        override fun onMeasure(widthMeasureSpec: Int, heightMeasureSpec: Int) {
            if (maxWidthFraction >= 1f) {
                super.onMeasure(widthMeasureSpec, heightMeasureSpec)
                return
            }
            val barW = this@TopBar.measuredWidth.takeIf { it > 0 } ?: resources.displayMetrics.widthPixels
            val capPx = (barW * maxWidthFraction).toInt().coerceAtLeast(dpi(96f))
            val mode = MeasureSpec.getMode(widthMeasureSpec)
            val size = MeasureSpec.getSize(widthMeasureSpec)
            val constrainedSpec = when (mode) {
                MeasureSpec.UNSPECIFIED -> MeasureSpec.makeMeasureSpec(capPx, MeasureSpec.AT_MOST)
                else -> MeasureSpec.makeMeasureSpec(minOf(size, capPx), MeasureSpec.AT_MOST)
            }
            super.onMeasure(constrainedSpec, heightMeasureSpec)
        }
    }

    companion object {
        const val MAX_CACHED_CHIPS = 32
        const val COMPACT_T9_PILL_MAX_WIDTH_FRACTION = 0.36f
        private const val MAX_LOCKED_CHIPS = 8
        private const val MAX_T9_PILLS = 16
    }
}
