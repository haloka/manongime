package link.socie.ime.ui

import android.annotation.SuppressLint
import android.content.Context
import android.content.res.ColorStateList
import android.graphics.Color
import android.graphics.RectF
import android.graphics.Typeface
import android.graphics.drawable.GradientDrawable
import android.graphics.drawable.RippleDrawable
import android.text.TextUtils
import android.util.TypedValue
import android.view.Gravity
import android.view.HapticFeedbackConstants
import android.view.View
import android.widget.FrameLayout
import android.widget.ImageView
import android.widget.LinearLayout
import android.widget.ScrollView
import android.widget.TextView
import link.socie.ime.R
import link.socie.ime.security.ClipboardEntry

/**
 * Encrypted clipboard history panel (`Panel.CLIPBOARD`), styled cohesively across all 5 skins.
 * - Top bar: segmented `全部` / `已置顶` pill switch with live counts + `Keystore 加密` security pill
 *   (swapping cleanly to inline two-tap `清空` when unpinned entries exist).
 * - Body: scrollable cards (1 column portrait, 2 columns landscape) with source/pin micro-badges,
 *   tactile ripple feedback, and an explicit `···` action button (in addition to long-press) opening
 *   the `PopupOverlay` action menu (`置顶`, `推送`, `复制`, `删除`).
 * - Bottom bar: `返回` · `直接粘贴系统剪贴板` · `退格` matching each skin's corner geometry.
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
    private val segTrack = LinearLayout(context)
    private val tabAll = TextView(context)
    private val tabPinned = TextView(context)
    private val shieldChip = TextView(context)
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

        // Top bar: segmented pill track + Keystore shield / Clear button
        header.orientation = HORIZONTAL
        header.gravity = Gravity.CENTER_VERTICAL
        header.setPadding(dpi(10f), dpi(5f), dpi(10f), dpi(5f))

        segTrack.orientation = HORIZONTAL
        segTrack.gravity = Gravity.CENTER_VERTICAL
        segTrack.setPadding(dpi(2.5f), dpi(2.5f), dpi(2.5f), dpi(2.5f))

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
        segTrack.addView(tabAll, LayoutParams(LayoutParams.WRAP_CONTENT, dpi(26f)))
        segTrack.addView(tabPinned, LayoutParams(LayoutParams.WRAP_CONTENT, dpi(26f)).apply { marginStart = dpi(2f) })

        shieldChip.text = "Keystore 加密"
        shieldChip.setTextSize(TypedValue.COMPLEX_UNIT_DIP, 11f)
        shieldChip.gravity = Gravity.CENTER_VERTICAL
        shieldChip.isSingleLine = true
        shieldChip.includeFontPadding = false
        shieldChip.compoundDrawablePadding = dpi(4f)
        shieldChip.setPadding(dpi(8f), 0, dpi(8f), 0)

        clearBtn.setTextSize(TypedValue.COMPLEX_UNIT_DIP, 12f)
        clearBtn.typeface = Typeface.create("sans-serif-medium", Typeface.NORMAL)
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

        header.addView(segTrack, LayoutParams(LayoutParams.WRAP_CONTENT, LayoutParams.WRAP_CONTENT))
        header.addView(View(context), LayoutParams(0, 1, 1f))
        header.addView(shieldChip, LayoutParams(LayoutParams.WRAP_CONTENT, dpi(26f)))
        header.addView(clearBtn, LayoutParams(LayoutParams.WRAP_CONTENT, dpi(28f)))
        addView(header, LayoutParams(LayoutParams.MATCH_PARENT, dpi(42f)))
        addView(headerDivider, LayoutParams(LayoutParams.MATCH_PARENT, dpi(1f)))

        // Scrollable card list
        scroll.isVerticalScrollBarEnabled = false
        scroll.overScrollMode = OVER_SCROLL_NEVER
        scroll.isFillViewport = true
        cardsContainer.orientation = VERTICAL
        cardsContainer.setPadding(dpi(8f), dpi(8f), dpi(8f), dpi(8f))
        scroll.addView(cardsContainer, LayoutParams(LayoutParams.MATCH_PARENT, LayoutParams.WRAP_CONTENT))
        addView(scroll, LayoutParams(LayoutParams.MATCH_PARENT, 0, 1f))

        // Bottom fixed action bar
        addView(bottomDivider, LayoutParams(LayoutParams.MATCH_PARENT, dpi(1f)))
        bottomBar.orientation = HORIZONTAL
        bottomBar.gravity = Gravity.CENTER_VERTICAL
        bottomBar.setPadding(dpi(6f), dpi(6f), dpi(6f), dpi(6f))

        backBtn.text = "返回"
        backBtn.setTextSize(TypedValue.COMPLEX_UNIT_DIP, 14f)
        backBtn.typeface = Typeface.create("sans-serif-medium", Typeface.NORMAL)
        backBtn.gravity = Gravity.CENTER
        backBtn.setOnClickListener {
            popups?.hideAll()
            listener.onClipboardBack()
        }

        pasteSysBtn.text = "直接粘贴系统剪贴板"
        pasteSysBtn.setTextSize(TypedValue.COMPLEX_UNIT_DIP, 13.5f)
        pasteSysBtn.typeface = Typeface.create("sans-serif-medium", Typeface.NORMAL)
        pasteSysBtn.gravity = Gravity.CENTER
        pasteSysBtn.compoundDrawablePadding = dpi(6f)
        pasteSysBtn.setPadding(dpi(12f), 0, dpi(12f), 0)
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

        bottomBar.addView(backBtn, LayoutParams(dpi(70f), LayoutParams.MATCH_PARENT))
        bottomBar.addView(
            pasteSysBtn,
            LayoutParams(0, LayoutParams.MATCH_PARENT, 1f).apply {
                marginStart = dpi(6f)
                marginEnd = dpi(6f)
            },
        )
        bottomBar.addView(backspaceBtn, LayoutParams(dpi(60f), LayoutParams.MATCH_PARENT))
        addView(bottomBar, LayoutParams(LayoutParams.MATCH_PARENT, dpi(48f)))

        applyTheme(theme)
    }

    private fun styleTab(tv: TextView, label: String, onClick: () -> Unit) {
        tv.text = label
        tv.setTextSize(TypedValue.COMPLEX_UNIT_DIP, 12.5f)
        tv.typeface = Typeface.create("sans-serif-medium", Typeface.NORMAL)
        tv.gravity = Gravity.CENTER
        tv.isSingleLine = true
        tv.includeFontPadding = false
        tv.setPadding(dpi(11f), 0, dpi(11f), 0)
        tv.setOnClickListener { onClick() }
    }

    fun applyTheme(t: KeyboardTheme) {
        theme = t
        setBackgroundColor(t.board)
        headerDivider.setBackgroundColor(t.sep)
        bottomDivider.setBackgroundColor(t.sep)
        val pastel = t.pastel
        backBtn.background = rippleKeyBackground(t, pastel?.sageBg ?: t.fn, KeyCorner.BOTTOM_LEFT)
        backBtn.setTextColor(pastel?.sageFg ?: t.text)
        pasteSysBtn.background = rippleKeyBackground(t, t.key, KeyCorner.NORMAL)
        pasteSysBtn.setTextColor(t.text)
        val clipIcon = context.getDrawable(R.drawable.ic_clipboard)!!.mutate().apply {
            setTint(t.icon)
            setBounds(0, 0, dpi(15f), dpi(15f))
        }
        pasteSysBtn.setCompoundDrawablesRelative(clipIcon, null, null, null)
        backspaceBtn.background = rippleKeyBackground(t, pastel?.apricotBg ?: t.fn, KeyCorner.BOTTOM_RIGHT)
        val bkRes = if (pastel != null) R.drawable.ic_pastel_backspace else R.drawable.ic_backspace
        backspaceBtn.setImageDrawable(context.getDrawable(bkRes)!!.mutate().apply { setTint(pastel?.apricotFg ?: t.text) })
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
        val t = theme
        val allCount = entries.size
        val pinnedCount = entries.count { it.pinned }
        tabAll.text = if (allCount > 0) "全部 · $allCount" else "全部"
        tabPinned.text = if (pinnedCount > 0) "已置顶 · $pinnedCount" else "已置顶"

        segTrack.background = GradientDrawable().apply {
            setColor(if (t.pastel != null) t.key else t.fn)
            cornerRadius = dp(t.pillRadiusDp + 2f)
            setStroke(dpi(if (t.keyBorder != null) 1.2f else 1f), t.keyBorder ?: t.sep)
        }

        val allActive = !pinnedOnly
        tabAll.setTextColor(if (allActive) t.pillText else t.muted)
        tabAll.background = if (allActive) pillDrawable(t.pillBg, t.pillRadiusDp) else null
        tabPinned.setTextColor(if (!allActive) t.pillText else t.muted)
        tabPinned.background = if (!allActive) pillDrawable(t.pillBg, t.pillRadiusDp) else null

        val hasUnpinned = entries.any { !it.pinned }
        val showClear = hasUnpinned && !pinnedOnly
        clearBtn.visibility = if (showClear) VISIBLE else GONE
        shieldChip.visibility = if (showClear) GONE else VISIBLE

        if (showClear) {
            clearBtn.text = if (confirmClearPending) "确认清空？" else "清空"
            clearBtn.setTextColor(if (confirmClearPending) t.accentText else t.muted)
            clearBtn.background = if (confirmClearPending) {
                pillDrawable(t.accent, t.pillRadiusDp)
            } else {
                rippleOver(null, t.pillRadiusDp)
            }
        } else {
            shieldChip.setTextColor(t.ok)
            shieldChip.background = GradientDrawable().apply {
                setColor(if (t.pastel != null) t.key else t.fn)
                cornerRadius = dp(99f)
                setStroke(dpi(1f), t.sep)
            }
            val lockIcon = context.getDrawable(R.drawable.ic_shield_lock)!!.mutate().apply {
                setTint(t.ok)
                setBounds(0, 0, dpi(13f), dpi(13f))
            }
            shieldChip.setCompoundDrawablesRelative(lockIcon, null, null, null)
        }
    }

    private fun rebuildCards() {
        cardsContainer.removeAllViews()
        val shown = if (pinnedOnly) entries.filter { it.pinned } else entries
        if (shown.isEmpty()) {
            cardsContainer.gravity = Gravity.CENTER
            val emptyCard = LinearLayout(context).apply {
                orientation = VERTICAL
                gravity = Gravity.CENTER_HORIZONTAL
                setPadding(dpi(18f), dpi(16f), dpi(18f), dpi(16f))
                background = GradientDrawable().apply {
                    setColor(theme.key)
                    cornerRadius = dp(theme.radiusDp)
                    setStroke(dpi(if (theme.keyBorder != null) 1.2f else 1f), theme.keyBorder ?: theme.sep)
                }
            }
            val iconCircle = FrameLayout(context).apply {
                background = GradientDrawable().apply {
                    shape = GradientDrawable.OVAL
                    setColor(theme.pastel?.skyBg ?: theme.fn)
                    if (theme.borderAllKeys && theme.keyBorder != null) {
                        setStroke(dpi(1.1f), theme.keyBorder!!)
                    }
                }
                addView(
                    ImageView(context).apply {
                        scaleType = ImageView.ScaleType.CENTER
                        setImageDrawable(
                            context.getDrawable(R.drawable.ic_clipboard)!!.mutate().apply {
                                setTint(theme.pastel?.skyFg ?: theme.icon)
                            },
                        )
                    },
                    FrameLayout.LayoutParams(
                        FrameLayout.LayoutParams.MATCH_PARENT,
                        FrameLayout.LayoutParams.MATCH_PARENT,
                    ),
                )
            }
            emptyCard.addView(iconCircle, LayoutParams(dpi(34f), dpi(34f)))

            emptyCard.addView(
                TextView(context).apply {
                    text = if (pinnedOnly) "暂无置顶片段" else "暂无加密剪贴板历史"
                    setTextSize(TypedValue.COMPLEX_UNIT_DIP, 13.5f)
                    typeface = Typeface.create("sans-serif-medium", Typeface.NORMAL)
                    setTextColor(theme.text)
                    gravity = Gravity.CENTER
                },
                LayoutParams(LayoutParams.WRAP_CONTENT, LayoutParams.WRAP_CONTENT).apply {
                    topMargin = dpi(8f)
                },
            )
            emptyCard.addView(
                TextView(context).apply {
                    text = if (pinnedOnly) {
                        "点卡片右侧「···」或长按即可置顶常用文本"
                    } else {
                        "复制文本或收到电脑推送后会加密保存在这里"
                    }
                    setTextSize(TypedValue.COMPLEX_UNIT_DIP, 11.5f)
                    setTextColor(theme.muted)
                    gravity = Gravity.CENTER
                },
                LayoutParams(LayoutParams.WRAP_CONTENT, LayoutParams.WRAP_CONTENT).apply {
                    topMargin = dpi(3f)
                },
            )
            cardsContainer.addView(
                emptyCard,
                LayoutParams(LayoutParams.MATCH_PARENT, LayoutParams.WRAP_CONTENT).apply {
                    marginStart = dpi(8f)
                    marginEnd = dpi(8f)
                },
            )
            return
        }

        cardsContainer.gravity = Gravity.TOP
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
            orientation = HORIZONTAL
            gravity = Gravity.CENTER_VERTICAL
            setPadding(dpi(11f), dpi(8f), dpi(8f), dpi(8f))
            background = rippleKeyBackground(theme, theme.key, KeyCorner.NORMAL)
            isClickable = true
            isFocusable = true
        }

        val leftCol = LinearLayout(context).apply {
            orientation = VERTICAL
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
            setPadding(0, dpi(5f), 0, 0)
        }

        if (entry.pinned) {
            val pinBg = theme.pastel?.apricotBg ?: theme.fn
            val pinFg = theme.pastel?.apricotFg ?: theme.accent
            metaRow.addView(
                microChip("置顶", pinBg, pinFg),
                LayoutParams(LayoutParams.WRAP_CONTENT, LayoutParams.WRAP_CONTENT).apply { marginEnd = dpi(5f) },
            )
        }
        val srcLabel = if (entry.isRemotePc) "⚡ ${entry.originDeviceName}" else "本机"
        val srcBg = if (entry.isRemotePc) (theme.pastel?.skyBg ?: theme.fn) else theme.fn
        val srcFg = if (entry.isRemotePc) (theme.pastel?.skyFg ?: theme.preedit) else theme.muted
        metaRow.addView(
            microChip(srcLabel, srcBg, srcFg),
            LayoutParams(LayoutParams.WRAP_CONTENT, LayoutParams.WRAP_CONTENT).apply { marginEnd = dpi(6f) },
        )

        val timeTv = TextView(context).apply {
            text = formatRelativeTime(nowMs - entry.createdUnixMs)
            setTextSize(TypedValue.COMPLEX_UNIT_DIP, 11f)
            setTextColor(theme.muted)
            isSingleLine = true
        }
        metaRow.addView(timeTv, LayoutParams(LayoutParams.WRAP_CONTENT, LayoutParams.WRAP_CONTENT))

        leftCol.addView(preview, LayoutParams(LayoutParams.MATCH_PARENT, LayoutParams.WRAP_CONTENT))
        leftCol.addView(metaRow, LayoutParams(LayoutParams.MATCH_PARENT, LayoutParams.WRAP_CONTENT))
        card.addView(leftCol, LayoutParams(0, LayoutParams.WRAP_CONTENT, 1f).apply { marginEnd = dpi(6f) })

        val moreBtn = TextView(context).apply {
            text = "···"
            setTextSize(TypedValue.COMPLEX_UNIT_DIP, 14f)
            typeface = Typeface.DEFAULT_BOLD
            setTextColor(theme.muted)
            gravity = Gravity.CENTER
            contentDescription = "更多操作"
            isClickable = true
            isFocusable = true
            background = rippleOver(
                GradientDrawable().apply {
                    setColor(theme.fn)
                    cornerRadius = dp(8f)
                },
                8f,
            )
            setOnClickListener {
                if (listener.hapticsEnabled()) performHapticFeedback(HapticFeedbackConstants.KEYBOARD_TAP)
                showCardMenu(card, entry)
            }
        }
        card.addView(moreBtn, LayoutParams(dpi(30f), dpi(30f)))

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

    private fun microChip(label: String, bg: Int, fg: Int): TextView = TextView(context).apply {
        text = label
        setTextSize(TypedValue.COMPLEX_UNIT_DIP, 10.5f)
        typeface = Typeface.create("sans-serif-medium", Typeface.NORMAL)
        setTextColor(fg)
        isSingleLine = true
        includeFontPadding = false
        ellipsize = TextUtils.TruncateAt.END
        maxWidth = dpi(120f)
        setPadding(dpi(6f), dpi(2f), dpi(6f), dpi(2f))
        background = GradientDrawable().apply {
            setColor(bg)
            cornerRadius = dp(6f)
        }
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

    private fun keyBackground(t: KeyboardTheme, fill: Int, corner: KeyCorner): GradientDrawable = GradientDrawable().apply {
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
        setStroke(dpi(if (t.keyBorder != null) t.keyBorderWidthDp else 1f), t.keyBorder ?: t.sep)
    }

    private fun rippleKeyBackground(t: KeyboardTheme, fill: Int, corner: KeyCorner): RippleDrawable {
        val content = keyBackground(t, fill, corner)
        val mask = keyBackground(t, Color.WHITE, corner)
        val rippleColor = if (t.dark) 0x26FFFFFF else 0x1A18181B
        return RippleDrawable(ColorStateList.valueOf(rippleColor), content, mask)
    }

    private fun rippleOver(content: GradientDrawable?, radiusDp: Float): RippleDrawable {
        val mask = GradientDrawable().apply {
            setColor(Color.WHITE)
            cornerRadius = dp(radiusDp)
        }
        val rippleColor = if (theme.dark) 0x26FFFFFF else 0x1A18181B
        return RippleDrawable(ColorStateList.valueOf(rippleColor), content, mask)
    }

    private fun pillDrawable(color: Int, radiusDp: Float) = GradientDrawable().apply {
        setColor(color)
        cornerRadius = dp(radiusDp)
        if (theme.borderAllKeys && theme.keyBorder != null) {
            setStroke(dpi(1.2f), theme.keyBorder!!)
        }
    }
}
