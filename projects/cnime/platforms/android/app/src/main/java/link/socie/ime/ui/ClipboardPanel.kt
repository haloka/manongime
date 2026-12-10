package link.socie.ime.ui

import android.annotation.SuppressLint
import android.content.Context
import android.graphics.RectF
import android.graphics.Typeface
import android.graphics.drawable.GradientDrawable
import android.text.TextUtils
import android.util.TypedValue
import android.view.Gravity
import android.view.HapticFeedbackConstants
import android.view.View
import android.widget.ImageView
import android.widget.LinearLayout
import android.widget.ScrollView
import android.widget.TextView
import link.socie.ime.R
import link.socie.ime.security.ClipboardEntry

/**
 * Encrypted clipboard history panel (`Panel.CLIPBOARD`), styled across all 4 keyboard skins.
 * - Top tabs: `全部` / `已置顶` + inline two-tap confirmation `清空` (keeps pinned items).
 * - Body: vertically scrollable cards (1 column portrait, 2 columns landscape); tap to commit,
 *   long-press for `PopupOverlay` actions (`置顶/取消置顶`, `推送到电脑`, `复制`, `删除`).
 * - Bottom bar: `返回` · `直接粘贴系统剪贴板` · `退格`.
 */
@SuppressLint("ViewConstructor")
class ClipboardPanel(context: Context, private val listener: Listener) : LinearLayout(context) {

    interface Listener {
        fun onClipboardCommit(entry: ClipboardEntry)
        fun onClipboardTogglePin(entry: ClipboardEntry)
        fun onClipboardPushToPc(entry: ClipboardEntry)
        fun onClipboardCopyLocal(entry: ClipboardEntry)
        fun onClipboardDelete(entry: ClipboardEntry)
        fun onClipboardClearUnpinned()
        fun onClipboardPasteSystem()
        fun onClipboardBack()
        fun onClipboardBackspace()
        fun canPushClipboardToPc(): Boolean
        fun hapticsEnabled(): Boolean
    }

    private val density = resources.displayMetrics.density
    private fun dp(v: Float) = v * density
    private fun dpi(v: Float) = (v * density + 0.5f).toInt()

    var popups: PopupOverlay? = null

    var compact: Boolean = false
        set(value) {
            if (field == value) return
            field = value
            rebuildCards()
        }

    private var theme: KeyboardTheme = Skins.of(Skins.COSMIC, false)
    private var entries: List<ClipboardEntry> = emptyList()
    private var pinnedOnly: Boolean = false
    private var confirmClearPending: Boolean = false
    private val resetConfirmClear = Runnable {
        confirmClearPending = false
        renderHeader()
    }

    private val header = LinearLayout(context)
    private val tabAll = TextView(context)
    private val tabPinned = TextView(context)
    private val clearBtn = TextView(context)
    private val headerDivider = View(context)

    private val scroll = ScrollView(context)
    private val cardsContainer = LinearLayout(context)

    private val bottomDivider = View(context)
    private val bottomBar = LinearLayout(context)
    private val backBtn = TextView(context)
    private val pasteSysBtn = TextView(context)
    private val backspaceBtn = ImageView(context)

    init {
        orientation = VERTICAL

        // Top tab bar
        header.orientation = HORIZONTAL
        header.gravity = Gravity.CENTER_VERTICAL
        header.setPadding(dpi(10f), dpi(4f), dpi(10f), dpi(4f))
        styleTab(tabAll, "全部") {
            if (pinnedOnly) {
                pinnedOnly = false
                renderHeader()
                rebuildCards()
            }
        }
        styleTab(tabPinned, "已置顶") {
            if (!pinnedOnly) {
                pinnedOnly = true
                renderHeader()
                rebuildCards()
            }
        }
        clearBtn.setTextSize(TypedValue.COMPLEX_UNIT_DIP, 12f)
        clearBtn.gravity = Gravity.CENTER
        clearBtn.isSingleLine = true
        clearBtn.setPadding(dpi(10f), 0, dpi(10f), 0)
        clearBtn.setOnClickListener {
            if (confirmClearPending) {
                removeCallbacks(resetConfirmClear)
                confirmClearPending = false
                renderHeader()
                listener.onClipboardClearUnpinned()
            } else {
                confirmClearPending = true
                renderHeader()
                removeCallbacks(resetConfirmClear)
                postDelayed(resetConfirmClear, 3_000L)
            }
        }
        header.addView(tabAll, LayoutParams(LayoutParams.WRAP_CONTENT, dpi(28f)).apply { marginEnd = dpi(6f) })
        header.addView(tabPinned, LayoutParams(LayoutParams.WRAP_CONTENT, dpi(28f)))
        header.addView(View(context), LayoutParams(0, 1, 1f))
        header.addView(clearBtn, LayoutParams(LayoutParams.WRAP_CONTENT, dpi(28f)))
        addView(header, LayoutParams(LayoutParams.MATCH_PARENT, dpi(36f)))
        addView(headerDivider, LayoutParams(LayoutParams.MATCH_PARENT, dpi(1f)))

        // Scrollable card list
        scroll.isVerticalScrollBarEnabled = false
        scroll.overScrollMode = OVER_SCROLL_NEVER
        cardsContainer.orientation = VERTICAL
        cardsContainer.setPadding(dpi(8f), dpi(6f), dpi(8f), dpi(6f))
        scroll.addView(cardsContainer, LayoutParams(LayoutParams.MATCH_PARENT, LayoutParams.WRAP_CONTENT))
        addView(scroll, LayoutParams(LayoutParams.MATCH_PARENT, 0, 1f))

        // Bottom fixed action bar
        addView(bottomDivider, LayoutParams(LayoutParams.MATCH_PARENT, dpi(1f)))
        bottomBar.orientation = HORIZONTAL
        bottomBar.gravity = Gravity.CENTER_VERTICAL
        bottomBar.setPadding(dpi(8f), dpi(5f), dpi(8f), dpi(5f))

        backBtn.text = "返回"
        backBtn.setTextSize(TypedValue.COMPLEX_UNIT_DIP, 14f)
        backBtn.gravity = Gravity.CENTER
        backBtn.setOnClickListener {
            popups?.hideAll()
            listener.onClipboardBack()
        }
        pasteSysBtn.text = "直接粘贴系统剪贴板"
        pasteSysBtn.setTextSize(TypedValue.COMPLEX_UNIT_DIP, 14f)
        pasteSysBtn.gravity = Gravity.CENTER
        pasteSysBtn.setOnClickListener {
            popups?.hideAll()
            listener.onClipboardPasteSystem()
        }
        backspaceBtn.scaleType = ImageView.ScaleType.CENTER
        backspaceBtn.contentDescription = "退格"
        backspaceBtn.setOnClickListener {
            popups?.hideAll()
            listener.onClipboardBackspace()
        }
        bottomBar.addView(backBtn, LayoutParams(dpi(68f), LayoutParams.MATCH_PARENT))
        bottomBar.addView(
            pasteSysBtn,
            LayoutParams(0, LayoutParams.MATCH_PARENT, 1f).apply {
                marginStart = dpi(6f)
                marginEnd = dpi(6f)
            },
        )
        bottomBar.addView(backspaceBtn, LayoutParams(dpi(58f), LayoutParams.MATCH_PARENT))
        addView(bottomBar, LayoutParams(LayoutParams.MATCH_PARENT, dpi(44f)))

        applyTheme(theme)
    }

    private fun styleTab(tv: TextView, label: String, onClick: () -> Unit) {
        tv.text = label
        tv.setTextSize(TypedValue.COMPLEX_UNIT_DIP, 13f)
        tv.typeface = Typeface.create("sans-serif-medium", Typeface.NORMAL)
        tv.gravity = Gravity.CENTER
        tv.isSingleLine = true
        tv.setPadding(dpi(12f), 0, dpi(12f), 0)
        tv.setOnClickListener { onClick() }
    }

    fun applyTheme(t: KeyboardTheme) {
        theme = t
        setBackgroundColor(t.board)
        headerDivider.setBackgroundColor(t.sep)
        bottomDivider.setBackgroundColor(t.sep)
        backBtn.background = keyBackground(t, t.fn)
        backBtn.setTextColor(t.text)
        pasteSysBtn.background = keyBackground(t, t.key)
        pasteSysBtn.setTextColor(t.text)
        backspaceBtn.background = keyBackground(t, t.fn)
        backspaceBtn.setImageDrawable(context.getDrawable(R.drawable.ic_backspace)!!.mutate().apply { setTint(t.text) })
        renderHeader()
        rebuildCards()
    }

    fun setEntries(items: List<ClipboardEntry>) {
        entries = items
        confirmClearPending = false
        removeCallbacks(resetConfirmClear)
        renderHeader()
        rebuildCards()
        scroll.scrollTo(0, 0)
    }

    fun cancelTouch() {
        removeCallbacks(resetConfirmClear)
        confirmClearPending = false
        popups?.hideAll()
    }

    private fun renderHeader() {
        val allActive = !pinnedOnly
        tabAll.setTextColor(if (allActive) theme.pillText else theme.icon)
        tabAll.background = if (allActive) rounded(theme.pillBg, theme.pillRadiusDp) else null
        tabPinned.setTextColor(if (!allActive) theme.pillText else theme.icon)
        tabPinned.background = if (!allActive) rounded(theme.pillBg, theme.pillRadiusDp) else null

        val hasUnpinned = entries.any { !it.pinned }
        clearBtn.visibility = if (hasUnpinned && !pinnedOnly) VISIBLE else INVISIBLE
        clearBtn.text = if (confirmClearPending) "确认清空？" else "清空"
        clearBtn.setTextColor(if (confirmClearPending) theme.accentText else theme.muted)
        clearBtn.background = if (confirmClearPending) rounded(theme.accent, theme.pillRadiusDp) else null
    }

    private fun rebuildCards() {
        cardsContainer.removeAllViews()
        val shown = if (pinnedOnly) entries.filter { it.pinned } else entries
        if (shown.isEmpty()) {
            val empty = TextView(context).apply {
                text = if (pinnedOnly) {
                    "暂无置顶片段\n长按任意剪贴板卡片可置顶保存"
                } else {
                    "暂无加密剪贴板历史\n复制文本或收到 PC 推送后会出现在这里"
                }
                setTextSize(TypedValue.COMPLEX_UNIT_DIP, 13f)
                setTextColor(theme.muted)
                gravity = Gravity.CENTER
                setPadding(dpi(16f), dpi(28f), dpi(16f), dpi(28f))
            }
            cardsContainer.addView(empty, LayoutParams(LayoutParams.MATCH_PARENT, LayoutParams.WRAP_CONTENT))
            return
        }

        val cols = if (compact) 2 else 1
        val nowMs = System.currentTimeMillis()
        var idx = 0
        while (idx < shown.size) {
            if (cols == 1) {
                val card = createCard(shown[idx], nowMs)
                cardsContainer.addView(
                    card,
                    LayoutParams(LayoutParams.MATCH_PARENT, LayoutParams.WRAP_CONTENT).apply {
                        bottomMargin = dpi(6f)
                    },
                )
                idx += 1
            } else {
                val row = LinearLayout(context).apply { orientation = HORIZONTAL }
                val left = createCard(shown[idx], nowMs)
                row.addView(left, LayoutParams(0, LayoutParams.MATCH_PARENT, 1f).apply { marginEnd = dpi(4f) })
                if (idx + 1 < shown.size) {
                    val right = createCard(shown[idx + 1], nowMs)
                    row.addView(right, LayoutParams(0, LayoutParams.MATCH_PARENT, 1f).apply { marginStart = dpi(4f) })
                } else {
                    row.addView(View(context), LayoutParams(0, 1, 1f).apply { marginStart = dpi(4f) })
                }
                cardsContainer.addView(
                    row,
                    LayoutParams(LayoutParams.MATCH_PARENT, LayoutParams.WRAP_CONTENT).apply {
                        bottomMargin = dpi(6f)
                    },
                )
                idx += 2
            }
        }
    }

    private fun createCard(entry: ClipboardEntry, nowMs: Long): View {
        val card = LinearLayout(context).apply {
            orientation = VERTICAL
            setPadding(dpi(10f), dpi(7f), dpi(10f), dpi(7f))
            background = keyBackground(theme, theme.key)
            isClickable = true
            isFocusable = true
        }
        val preview = TextView(context).apply {
            text = entry.text.replace('\r', ' ').replace('\n', ' ').trim()
            setTextSize(TypedValue.COMPLEX_UNIT_DIP, 14f)
            setTextColor(theme.text)
            maxLines = 2
            ellipsize = TextUtils.TruncateAt.END
        }
        val metaRow = LinearLayout(context).apply {
            orientation = HORIZONTAL
            gravity = Gravity.CENTER_VERTICAL
            setPadding(0, dpi(3f), 0, 0)
        }
        val sourceText = buildString {
            if (entry.pinned) append("📌 ")
            if (entry.isRemotePc) append("PC · ${entry.originDeviceName}") else append("本机")
        }
        val sourceTv = TextView(context).apply {
            text = sourceText
            setTextSize(TypedValue.COMPLEX_UNIT_DIP, 11f)
            setTextColor(if (entry.isRemotePc) theme.preedit else theme.muted)
            isSingleLine = true
            ellipsize = TextUtils.TruncateAt.END
        }
        val timeTv = TextView(context).apply {
            text = formatRelativeTime(nowMs - entry.createdUnixMs)
            setTextSize(TypedValue.COMPLEX_UNIT_DIP, 11f)
            setTextColor(theme.muted)
            isSingleLine = true
        }
        metaRow.addView(sourceTv, LayoutParams(0, LayoutParams.WRAP_CONTENT, 1f))
        metaRow.addView(timeTv, LayoutParams(LayoutParams.WRAP_CONTENT, LayoutParams.WRAP_CONTENT).apply { marginStart = dpi(8f) })
        card.addView(preview, LayoutParams(LayoutParams.MATCH_PARENT, LayoutParams.WRAP_CONTENT))
        card.addView(metaRow, LayoutParams(LayoutParams.MATCH_PARENT, LayoutParams.WRAP_CONTENT))

        card.setOnClickListener {
            if (listener.hapticsEnabled()) performHapticFeedback(HapticFeedbackConstants.KEYBOARD_TAP)
            popups?.hideAll()
            listener.onClipboardCommit(entry)
        }
        card.setOnLongClickListener { view ->
            if (listener.hapticsEnabled()) performHapticFeedback(HapticFeedbackConstants.LONG_PRESS)
            showCardMenu(view, entry)
            true
        }
        return card
    }

    private fun showCardMenu(anchorView: View, entry: ClipboardEntry) {
        val ov = popups ?: return
        val canPush = listener.canPushClipboardToPc()
        val items = ArrayList<PopupOverlay.MenuItem>()
        val actions = ArrayList<() -> Unit>()

        items.add(PopupOverlay.MenuItem(if (entry.pinned) "取消置顶" else "置顶", if (entry.pinned) "移回普通历史" else "永久保留"))
        actions.add { listener.onClipboardTogglePin(entry) }

        if (canPush) {
            items.add(PopupOverlay.MenuItem("推送", "发送到已配对电脑"))
            actions.add { listener.onClipboardPushToPc(entry) }
        }
        items.add(PopupOverlay.MenuItem("复制", "写入系统剪贴板"))
        actions.add { listener.onClipboardCopyLocal(entry) }

        items.add(PopupOverlay.MenuItem("删除", "从历史中移除"))
        actions.add { listener.onClipboardDelete(entry) }

        val title = entry.text.replace('\r', ' ').replace('\n', ' ').trim().take(18)
        val (ox, oy) = ov.offsetOf(anchorView)
        val rect = RectF(ox, oy, ox + anchorView.width, oy + anchorView.height)
        ov.showMenu(rect, PopupOverlay.Menu(title, items))
        ov.pinMenu { idx -> actions.getOrNull(idx)?.invoke() }
    }

    private fun formatRelativeTime(diffMs: Long): String {
        val sec = (diffMs / 1000L).coerceAtLeast(0L)
        return when {
            sec < 60L -> "刚刚"
            sec < 3600L -> "${sec / 60L} 分钟前"
            sec < 86400L -> "${sec / 3600L} 小时前"
            else -> "${sec / 86400L} 天前"
        }
    }

    private fun keyBackground(t: KeyboardTheme, fill: Int) = GradientDrawable().apply {
        setColor(fill)
        cornerRadius = dp(t.radiusDp)
        setStroke(dpi(1f), t.keyBorder ?: t.sep)
    }

    private fun rounded(color: Int, radiusDp: Float) = GradientDrawable().apply {
        setColor(color)
        cornerRadius = dp(radiusDp)
    }
}
