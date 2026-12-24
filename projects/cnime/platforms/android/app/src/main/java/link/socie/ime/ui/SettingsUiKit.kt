package link.socie.ime.ui

import android.animation.ValueAnimator
import android.content.Context
import android.content.res.ColorStateList
import android.graphics.Canvas
import android.graphics.Color
import android.graphics.Paint
import android.graphics.RectF
import android.graphics.Typeface
import android.graphics.drawable.GradientDrawable
import android.graphics.drawable.RippleDrawable
import android.text.TextUtils
import android.util.TypedValue
import android.view.Gravity
import android.view.View
import android.view.ViewOutlineProvider
import android.view.animation.DecelerateInterpolator
import android.widget.EditText
import android.widget.FrameLayout
import android.widget.ImageView
import android.widget.LinearLayout
import android.widget.TextView
import link.socie.ime.R

/**
 * DayNight design tokens aligned with the desktop Paper & Ink design system
 * and `mobile-settings-redesign.ploom.json`.
 */
data class SettingsPalette(
    val dark: Boolean,
    val pageBg: Int,
    val cardBg: Int,
    val sunkenBg: Int,
    val stroke: Int,
    val divider: Int,
    val accent: Int,
    val accentSoftBg: Int,
    val accentSoftBorder: Int,
    val accentOnFill: Int,
    val ink: Int,
    val inkSecondary: Int,
    val inkMuted: Int,
    val switchOffTrack: Int,
    val switchThumb: Int,
    val okBg: Int,
    val okBorder: Int,
    val okFg: Int,
    val okChipBg: Int,
    val warnBg: Int,
    val warnBorder: Int,
    val warnFg: Int,
    val infoBg: Int,
    val infoBorder: Int,
    val infoFg: Int,
    val dangerBg: Int,
    val dangerFg: Int,
    val dangerSoftFg: Int,
    val rippleColor: Int,
) {
    companion object {
        private fun c(rgb: Long): Int = (0xFF000000L or rgb).toInt()
        private fun a(argb: Long): Int = argb.toInt()

        val LIGHT = SettingsPalette(
            dark = false,
            pageBg = c(0xF4F3EF),
            cardBg = c(0xFFFFFF),
            sunkenBg = c(0xF1EFE9),
            stroke = c(0xE2DFD8),
            divider = c(0xECEAE4),
            accent = c(0xB94420),
            accentSoftBg = c(0xFDF5F2),
            accentSoftBorder = c(0xB94420),
            accentOnFill = c(0xFFFFFF),
            ink = c(0x18181B),
            inkSecondary = c(0x52525B),
            inkMuted = c(0x71706A),
            switchOffTrack = c(0xD6D3CB),
            switchThumb = c(0xFFFFFF),
            okBg = c(0xF3FBF6),
            okBorder = c(0xB9E4CA),
            okFg = c(0x15803D),
            okChipBg = c(0xE1F7EA),
            warnBg = c(0xFFF8EE),
            warnBorder = c(0xF3CFA0),
            warnFg = c(0x9A5508),
            infoBg = c(0xEFF6FF),
            infoBorder = c(0xBFDBFE),
            infoFg = c(0x1D4ED8),
            dangerBg = c(0xDC2626),
            dangerFg = c(0xFFFFFF),
            dangerSoftFg = c(0xB91C1C),
            rippleColor = a(0x1818181B),
        )

        val DARK = SettingsPalette(
            dark = true,
            pageBg = c(0x121317),
            cardBg = c(0x1B1D24),
            sunkenBg = c(0x232630),
            stroke = c(0x2C2F3A),
            divider = c(0x272A35),
            accent = c(0xE06A45),
            accentSoftBg = c(0x271C19),
            accentSoftBorder = c(0xE06A45),
            accentOnFill = c(0xFFFFFF),
            ink = c(0xF2F3F7),
            inkSecondary = c(0xC6C9D4),
            inkMuted = c(0x8E92A0),
            switchOffTrack = c(0x393D4C),
            switchThumb = c(0xF8F9FC),
            okBg = c(0x15281F),
            okBorder = c(0x25523B),
            okFg = c(0x7FE2AB),
            okChipBg = c(0x1D3B2C),
            warnBg = c(0x2E2214),
            warnBorder = c(0x5E4320),
            warnFg = c(0xF5BE68),
            infoBg = c(0x162338),
            infoBorder = c(0x2A4670),
            infoFg = c(0x8BC1FF),
            dangerBg = c(0xDC2626),
            dangerFg = c(0xFFFFFF),
            dangerSoftFg = c(0xF87171),
            rippleColor = a(0x26FFFFFF),
        )

        fun of(dark: Boolean): SettingsPalette = if (dark) DARK else LIGHT
    }
}

/** Visual metadata for the 5 skin cards so order, tags, and descriptions stay single-sourced. */
data class SkinCardMeta(
    val skinId: Int,
    val featured: Boolean,
    val badge: String?,
    val badgeIsInfo: Boolean,
    val lightSubtitle: String,
    val darkSubtitle: String,
)

object SettingsSkinCatalog {
    val ITEMS: List<SkinCardMeta> = listOf(
        SkinCardMeta(
            skinId = Skins.PASTEL,
            featured = true,
            badge = "新",
            badgeIsInfo = true,
            lightSubtitle = "手绘描边 · 马卡龙鹅卵石",
            darkSubtitle = "暗夜炭底 · 低饱和马卡龙",
        ),
        SkinCardMeta(
            skinId = Skins.COSMIC,
            featured = true,
            badge = "默认",
            badgeIsInfo = false,
            lightSubtitle = "微暖奶白 · 桌面同款经典",
            darkSubtitle = "深邃蓝黑 · 暖白高亮",
        ),
        SkinCardMeta(
            skinId = Skins.PLAIN,
            featured = false,
            badge = null,
            badgeIsInfo = false,
            lightSubtitle = "克制中性灰",
            darkSubtitle = "中性石墨暗",
        ),
        SkinCardMeta(
            skinId = Skins.FROST,
            featured = false,
            badge = null,
            badgeIsInfo = false,
            lightSubtitle = "清透冰蓝线框",
            darkSubtitle = "深海霜蓝暗",
        ),
        SkinCardMeta(
            skinId = Skins.INK,
            featured = false,
            badge = null,
            badgeIsInfo = false,
            lightSubtitle = "高对比极简墨纸",
            darkSubtitle = "暖炭高对比",
        ),
    )

    fun swatchesFor(skinId: Int, dark: Boolean): List<Int> {
        val t = Skins.of(skinId, dark)
        return if (t.pastel != null) {
            listOf(t.key, t.pastel.skyBg, t.pastel.apricotBg, t.pastel.sageBg, t.pastel.coralBg)
        } else if (skinId == Skins.COSMIC) {
            listOf(t.board, t.key, t.fn, t.accent)
        } else {
            listOf(t.board, t.key, t.accent)
        }
    }
}

/** Custom smooth pill switch drawn directly on Canvas so it matches the Paper & Ink accent on every OEM ROM. */
class TactileSwitchView(
    context: Context,
    private val palette: SettingsPalette,
) : View(context) {
    private val density = resources.displayMetrics.density
    private val paint = Paint(Paint.ANTI_ALIAS_FLAG)
    private val trackRect = RectF()
    private var progress = 0f
    private var animator: ValueAnimator? = null

    var isChecked: Boolean = false
        private set

    var onCheckedChanged: ((Boolean) -> Unit)? = null

    init {
        isClickable = true
        isFocusable = true
        setOnClickListener {
            setChecked(!isChecked, animate = true, notify = true)
        }
    }

    fun setChecked(checked: Boolean, animate: Boolean = false, notify: Boolean = false) {
        val changed = isChecked != checked
        isChecked = checked
        animator?.cancel()
        val target = if (checked) 1f else 0f
        if (animate && changed && isAttachedToWindow) {
            animator = ValueAnimator.ofFloat(progress, target).apply {
                duration = 150L
                interpolator = DecelerateInterpolator()
                addUpdateListener {
                    progress = it.animatedValue as Float
                    invalidate()
                }
                start()
            }
        } else {
            progress = target
            invalidate()
        }
        if (changed && notify) {
            onCheckedChanged?.invoke(checked)
        }
    }

    override fun onMeasure(widthMeasureSpec: Int, heightMeasureSpec: Int) {
        val w = (44f * density + 0.5f).toInt()
        val h = (26f * density + 0.5f).toInt()
        setMeasuredDimension(w, h)
    }

    override fun onDraw(canvas: Canvas) {
        val w = width.toFloat()
        val h = height.toFloat()
        val radius = h / 2f
        trackRect.set(0f, 0f, w, h)

        paint.color = blendColor(palette.switchOffTrack, palette.accent, progress)
        canvas.drawRoundRect(trackRect, radius, radius, paint)

        val inset = 3f * density
        val thumbR = (h - inset * 2f) / 2f
        val startCx = inset + thumbR
        val endCx = w - inset - thumbR
        val cx = startCx + (endCx - startCx) * progress
        val cy = h / 2f

        paint.color = if (palette.dark) 0x33000000 else 0x22000000
        canvas.drawCircle(cx, cy + 0.8f * density, thumbR, paint)

        paint.color = palette.switchThumb
        canvas.drawCircle(cx, cy, thumbR, paint)
    }

    override fun onDetachedFromWindow() {
        animator?.cancel()
        super.onDetachedFromWindow()
    }

    private fun blendColor(from: Int, to: Int, ratio: Float): Int {
        val t = ratio.coerceIn(0f, 1f)
        val r = (Color.red(from) + (Color.red(to) - Color.red(from)) * t).toInt()
        val g = (Color.green(from) + (Color.green(to) - Color.green(from)) * t).toInt()
        val b = (Color.blue(from) + (Color.blue(to) - Color.blue(from)) * t).toInt()
        return Color.rgb(r, g, b)
    }
}

/** Reusable pill segmented control (2..5 options) with crisp selected pill elevation. */
class SegmentedPillBar(
    context: Context,
    private val palette: SettingsPalette,
    labels: List<String>,
    initialIndex: Int = 0,
    private val compact: Boolean = false,
    private val accentActiveInDark: Boolean = false,
    private val onSelected: (Int) -> Unit,
) : LinearLayout(context) {
    private val buttons = ArrayList<TextView>(labels.size)
    private var selectedIndex: Int = initialIndex.coerceIn(0, (labels.size - 1).coerceAtLeast(0))
    private val density = resources.displayMetrics.density

    private fun dp(v: Float): Int = (v * density + 0.5f).toInt()

    init {
        orientation = HORIZONTAL
        gravity = Gravity.CENTER_VERTICAL
        val pad = dp(3f)
        setPadding(pad, pad, pad, pad)
        background = GradientDrawable().apply {
            setColor(palette.sunkenBg)
            cornerRadius = dp(if (compact) 11f else 12f).toFloat()
            setStroke(dp(1f), palette.stroke)
        }

        labels.forEachIndexed { idx, label ->
            val tv = TextView(context).apply {
                text = label
                gravity = Gravity.CENTER
                maxLines = 1
                ellipsize = TextUtils.TruncateAt.END
                setTextSize(TypedValue.COMPLEX_UNIT_DIP, if (compact) 12.5f else 13f)
                setPadding(
                    dp(if (compact) 10f else 8f),
                    dp(if (compact) 6f else 8f),
                    dp(if (compact) 10f else 8f),
                    dp(if (compact) 6f else 8f),
                )
                setOnClickListener {
                    if (selectedIndex != idx) {
                        setSelectedIndex(idx, notify = true)
                    }
                }
            }
            buttons += tv
            val lp = if (compact) {
                LayoutParams(LayoutParams.WRAP_CONTENT, LayoutParams.WRAP_CONTENT)
            } else {
                LayoutParams(0, LayoutParams.WRAP_CONTENT, 1f)
            }
            addView(tv, lp)
        }
        applySelectionVisuals()
    }

    fun currentIndex(): Int = selectedIndex

    fun setSelectedIndex(index: Int, notify: Boolean = false) {
        val clamped = index.coerceIn(0, (buttons.size - 1).coerceAtLeast(0))
        val changed = clamped != selectedIndex
        selectedIndex = clamped
        applySelectionVisuals()
        if (changed && notify) {
            onSelected(clamped)
        }
    }

    private fun applySelectionVisuals() {
        val r = dp(if (compact) 8.5f else 9.5f).toFloat()
        buttons.forEachIndexed { idx, tv ->
            val active = idx == selectedIndex
            if (active) {
                val fill = if (palette.dark && accentActiveInDark) palette.accent else if (palette.dark) 0xFF2E3240.toInt() else palette.cardBg
                val fg = if (palette.dark && accentActiveInDark) palette.accentOnFill else palette.ink
                tv.setTextColor(fg)
                tv.typeface = Typeface.DEFAULT_BOLD
                tv.background = GradientDrawable().apply {
                    setColor(fill)
                    cornerRadius = r
                    if (!palette.dark) {
                        setStroke(dp(0.75f), palette.stroke)
                    }
                }
                tv.elevation = if (palette.dark) 0f else dp(1.5f).toFloat()
            } else {
                tv.setTextColor(palette.inkMuted)
                tv.typeface = Typeface.DEFAULT
                tv.background = null
                tv.elevation = 0f
            }
        }
    }
}

/** Factory helpers keeping `SettingsActivity` clean, consistent, and free of repetitive boilerplate. */
class SettingsUiKit(
    private val context: Context,
    val palette: SettingsPalette,
) {
    private val density = context.resources.displayMetrics.density

    fun dp(v: Float): Int = (v * density + 0.5f).toInt()

    fun roundedBg(
        fill: Int,
        radiusDp: Float,
        strokeColor: Int? = null,
        strokeWidthDp: Float = 1f,
    ): GradientDrawable = GradientDrawable().apply {
        setColor(fill)
        cornerRadius = dp(radiusDp).toFloat()
        if (strokeColor != null) {
            setStroke(dp(strokeWidthDp).coerceAtLeast(1), strokeColor)
        }
    }

    fun rippleRoundedBg(
        fill: Int,
        radiusDp: Float,
        strokeColor: Int? = null,
        strokeWidthDp: Float = 1f,
    ): RippleDrawable {
        val content = roundedBg(fill, radiusDp, strokeColor, strokeWidthDp)
        val mask = roundedBg(Color.WHITE, radiusDp)
        return RippleDrawable(ColorStateList.valueOf(palette.rippleColor), content, mask)
    }

    fun pandaBadge(sizeDp: Float = 38f, radiusDp: Float = 11f): FrameLayout {
        val px = dp(sizeDp)
        return FrameLayout(context).apply {
            background = roundedBg(0xFFE55D32.toInt(), radiusDp)
            outlineProvider = ViewOutlineProvider.BACKGROUND
            clipToOutline = true
            layoutParams = LinearLayout.LayoutParams(px, px)
            addView(
                ImageView(context).apply {
                    setImageResource(R.drawable.ic_launcher_foreground)
                    scaleType = ImageView.ScaleType.CENTER_CROP
                    scaleX = 1.42f
                    scaleY = 1.42f
                },
                FrameLayout.LayoutParams(
                    FrameLayout.LayoutParams.MATCH_PARENT,
                    FrameLayout.LayoutParams.MATCH_PARENT,
                ),
            )
        }
    }

    fun card(
        fill: Int = palette.cardBg,
        stroke: Int = palette.stroke,
        padH: Float = 16f,
        padV: Float = 14f,
        radiusDp: Float = 15f,
    ): LinearLayout = LinearLayout(context).apply {
        orientation = LinearLayout.VERTICAL
        setPadding(dp(padH), dp(padV), dp(padH), dp(padV))
        background = roundedBg(fill, radiusDp, stroke, 1f)
    }

    fun cardMarginParams(topDp: Float = 12f): LinearLayout.LayoutParams =
        LinearLayout.LayoutParams(
            LinearLayout.LayoutParams.MATCH_PARENT,
            LinearLayout.LayoutParams.WRAP_CONTENT,
        ).apply {
            topMargin = dp(topDp)
        }

    fun label(
        text: String,
        sizeDp: Float,
        color: Int = palette.ink,
        bold: Boolean = false,
        mono: Boolean = false,
    ): TextView = TextView(context).apply {
        this.text = text
        setTextSize(TypedValue.COMPLEX_UNIT_DIP, sizeDp)
        setTextColor(color)
        typeface = when {
            mono && bold -> Typeface.create(Typeface.MONOSPACE, Typeface.BOLD)
            mono -> Typeface.MONOSPACE
            bold -> Typeface.DEFAULT_BOLD
            else -> Typeface.DEFAULT
        }
    }

    fun cardHeader(
        title: String,
        trailingView: View? = null,
        subtitleText: String? = null,
    ): LinearLayout = LinearLayout(context).apply {
        orientation = LinearLayout.HORIZONTAL
        gravity = Gravity.CENTER_VERTICAL
        addView(
            label(title, 15.5f, palette.ink, bold = true),
            LinearLayout.LayoutParams(0, LinearLayout.LayoutParams.WRAP_CONTENT, 1f),
        )
        if (trailingView != null) {
            addView(trailingView)
        } else if (!subtitleText.isNullOrEmpty()) {
            addView(label(subtitleText, 12f, palette.inkMuted))
        }
    }

    fun badge(
        text: String,
        bg: Int = palette.sunkenBg,
        fg: Int = palette.inkSecondary,
        border: Int? = palette.stroke,
        mono: Boolean = false,
    ): TextView = label(text, 11.5f, fg, bold = true, mono = mono).apply {
        setPadding(dp(9f), dp(3.5f), dp(9f), dp(3.5f))
        background = roundedBg(bg, 99f, border, 1f)
    }

    fun divider(verticalMarginDp: Float = 11f): View = View(context).apply {
        setBackgroundColor(palette.divider)
        layoutParams = LinearLayout.LayoutParams(
            LinearLayout.LayoutParams.MATCH_PARENT,
            dp(1f).coerceAtLeast(1),
        ).apply {
            topMargin = dp(verticalMarginDp)
            bottomMargin = dp(verticalMarginDp)
        }
    }

    enum class ButtonStyle { PRIMARY, SECONDARY, GHOST, DANGER }

    fun pillButton(
        text: String,
        style: ButtonStyle = ButtonStyle.SECONDARY,
        compact: Boolean = false,
        mono: Boolean = false,
        onClick: () -> Unit,
    ): TextView {
        val (bg, fg, stroke) = when (style) {
            ButtonStyle.PRIMARY -> Triple(palette.accent, palette.accentOnFill, null)
            ButtonStyle.SECONDARY -> Triple(palette.sunkenBg, palette.ink, palette.stroke)
            ButtonStyle.GHOST -> Triple(Color.TRANSPARENT, palette.inkSecondary, null)
            // Outlined, so a destructive action never outweighs the primary one beside it.
            ButtonStyle.DANGER -> Triple(Color.TRANSPARENT, palette.dangerSoftFg, palette.dangerSoftFg)
        }
        return label(text, if (compact) 12.5f else 13.5f, fg, bold = style != ButtonStyle.GHOST, mono = mono).apply {
            gravity = Gravity.CENTER
            isClickable = true
            isFocusable = true
            minHeight = dp(if (compact) 34f else 40f)
            setPadding(
                dp(if (compact) 13f else 16f),
                dp(if (compact) 6f else 9f),
                dp(if (compact) 13f else 16f),
                dp(if (compact) 6f else 9f),
            )
            background = rippleRoundedBg(bg, if (compact) 17f else 20f, stroke, 1f)
            setOnClickListener { onClick() }
        }
    }

    fun switchRow(
        title: String,
        subtitle: String,
        checked: Boolean,
        onToggle: (Boolean) -> Unit,
    ): Pair<LinearLayout, TactileSwitchView> {
        val sw = TactileSwitchView(context, palette).apply {
            setChecked(checked, animate = false, notify = false)
            contentDescription = title
            onCheckedChanged = onToggle
        }
        val textCol = LinearLayout(context).apply {
            orientation = LinearLayout.VERTICAL
            addView(label(title, 14f, palette.ink, bold = false))
            addView(
                label(subtitle, 12f, palette.inkMuted).apply {
                    setLineSpacing(dp(2f).toFloat(), 1f)
                },
                LinearLayout.LayoutParams(
                    LinearLayout.LayoutParams.MATCH_PARENT,
                    LinearLayout.LayoutParams.WRAP_CONTENT,
                ).apply { topMargin = dp(2.5f) },
            )
        }
        val row = LinearLayout(context).apply {
            orientation = LinearLayout.HORIZONTAL
            gravity = Gravity.CENTER_VERTICAL
            minimumHeight = dp(48f)
            setPadding(0, dp(2f), 0, dp(2f))
            addView(
                textCol,
                LinearLayout.LayoutParams(0, LinearLayout.LayoutParams.WRAP_CONTENT, 1f).apply {
                    marginEnd = dp(12f)
                },
            )
            addView(sw)
            setOnClickListener { sw.setChecked(!sw.isChecked, animate = true, notify = true) }
        }
        return row to sw
    }

    fun styledEditText(
        hint: String,
        inputType: Int,
        mono: Boolean = false,
        minLines: Int = 1,
    ): EditText = EditText(context).apply {
        this.hint = hint
        this.inputType = inputType
        importantForAutofill = View.IMPORTANT_FOR_AUTOFILL_NO
        setTextSize(TypedValue.COMPLEX_UNIT_DIP, 14f)
        setTextColor(palette.ink)
        setHintTextColor(palette.inkMuted)
        if (mono) typeface = Typeface.MONOSPACE
        setPadding(dp(12f), dp(10f), dp(12f), dp(10f))
        background = roundedBg(palette.sunkenBg, 11f, palette.stroke, 1f)
        if (minLines > 1) {
            this.minLines = minLines
            gravity = Gravity.TOP or Gravity.START
        } else {
            gravity = Gravity.CENTER_VERTICAL or Gravity.START
        }
    }

    fun infoBanner(
        title: String,
        body: String,
        bg: Int,
        border: Int,
        fg: Int,
    ): LinearLayout = LinearLayout(context).apply {
        orientation = LinearLayout.VERTICAL
        setPadding(dp(12f), dp(10f), dp(12f), dp(10f))
        background = roundedBg(bg, 11f, border, 1f)
        addView(label(title, 13f, fg, bold = true))
        addView(
            label(body, 12f, palette.inkSecondary).apply {
                setLineSpacing(dp(2f).toFloat(), 1f)
            },
            LinearLayout.LayoutParams(
                LinearLayout.LayoutParams.MATCH_PARENT,
                LinearLayout.LayoutParams.WRAP_CONTENT,
            ).apply { topMargin = dp(3f) },
        )
    }

    fun swatchDot(fill: Int, rimColor: Int, sizeDp: Float): View = View(context).apply {
        val px = dp(sizeDp)
        layoutParams = LinearLayout.LayoutParams(px, px)
        background = GradientDrawable().apply {
            shape = GradientDrawable.OVAL
            setColor(fill)
            setStroke(dp(1f).coerceAtLeast(1), rimColor)
        }
    }
}
