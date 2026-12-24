package link.socie.ime.ui

import android.annotation.SuppressLint
import android.content.Context
import android.graphics.Canvas
import android.graphics.Paint
import android.graphics.Rect
import android.graphics.RectF
import android.graphics.Typeface
import android.view.MotionEvent
import android.view.View
import kotlin.math.max
import kotlin.math.min

/**
 * Sits over the whole keyboard (top bar included) and draws the key preview bubble, the long-press
 * choices and long-press menus, so a bubble above the top row can overlap the candidate bar.
 * It takes touches only while a menu stays open after the finger left it ([pinMenu]).
 */
class PopupOverlay(context: Context) : View(context) {

    /** One menu line: a small verb (上屏, 复制, 收藏) and the text it acts on. */
    data class MenuItem(val verb: String, val text: String)

    /** A long-press menu; [title] is an unselectable first line (U+2192 · 向右的箭头). */
    class Menu(val title: String?, val items: List<MenuItem>)

    var theme: KeyboardTheme = Skins.of(Skins.COSMIC, false)
        set(value) {
            field = value
            invalidate()
        }

    private val density = resources.displayMetrics.density
    private fun dp(v: Float) = v * density

    private var previewRect: RectF? = null
    private var previewText = ""
    private var previewFace: Typeface = Typeface.DEFAULT

    private var options: List<String> = emptyList()
    private var optionsFace: Typeface = Typeface.DEFAULT
    private var optionWidths = FloatArray(0)
    private val optionsRect = RectF()
    private var selected = 0

    private var menu: Menu? = null
    private val menuRect = RectF()
    private var menuSelected = -1
    private var menuVerbW = 0f
    private var pinned: ((Int) -> Unit)? = null

    /** True while a long-press menu (active drag or pinned tap-to-pick) is currently visible. */
    val hasOpenMenu: Boolean
        get() = menu != null

    /** Optional hook invoked whenever an open menu closes via [hideAll]. */
    var onMenuDismissed: (() -> Unit)? = null

    private val paint = Paint(Paint.ANTI_ALIAS_FLAG)
    private val textPaint = Paint(Paint.ANTI_ALIAS_FLAG).apply { textAlign = Paint.Align.CENTER }
    private val bounds = Rect()

    init {
        isClickable = false
        isFocusable = false
        importantForAccessibility = IMPORTANT_FOR_ACCESSIBILITY_NO
    }

    private fun ensureSoftwareLayer() {
        if (layerType != LAYER_TYPE_SOFTWARE) setLayerType(LAYER_TYPE_SOFTWARE, null)
    }

    /**
     * Never asks for height of its own: as a MATCH_PARENT child it would otherwise take all the
     * height the window offers and turn the keyboard full screen. The parent then stretches it to
     * the keyboard's height.
     */
    override fun onMeasure(widthMeasureSpec: Int, heightMeasureSpec: Int) {
        val h = if (MeasureSpec.getMode(heightMeasureSpec) == MeasureSpec.EXACTLY) MeasureSpec.getSize(heightMeasureSpec) else 0
        setMeasuredDimension(MeasureSpec.getSize(widthMeasureSpec), h)
    }

    fun showPreview(key: RectF, text: String, mono: Boolean, emoji: Boolean = false) {
        ensureSoftwareLayer()
        // Follows the key: shorter on landscape's short rows, never as wide as a landscape key,
        // but wide enough for a kaomoji or ->, up to a little more than its key.
        previewFace = when {
            emoji -> EmojiFont.typeface
            mono -> Typeface.MONOSPACE
            else -> Typeface.DEFAULT
        }
        textPaint.typeface = previewFace
        textPaint.textSize = dp(30f)
        val textW = textPaint.measureText(text)
        var w = (key.width() * 1.1f).coerceIn(dp(52f), dp(72f))
        if (textW + dp(16f) > w) w = min(textW + dp(16f), max(w, key.width() + dp(8f)))
        val h = (key.height() * 1.26f).coerceIn(dp(42f), dp(58f))
        val left = (key.centerX() - w / 2f).coerceIn(dp(2f), max(dp(2f), width - w - dp(2f)))
        val top = max(0f, key.top - dp(6f) - h)
        previewRect = RectF(left, top, left + w, top + h)
        previewText = text
        invalidate()
    }

    fun hidePreview() {
        if (previewRect == null) return
        previewRect = null
        if (options.isEmpty() && menu == null && layerType != LAYER_TYPE_NONE) setLayerType(LAYER_TYPE_NONE, null)
        invalidate()
    }

    /** Long-press choices in a row above [key]; each cell as wide as its text needs. */
    fun showOptions(key: RectF, choices: List<String>, preselect: Int = 0, emoji: Boolean = false) {
        if (choices.isEmpty()) return
        ensureSoftwareLayer()
        options = choices
        selected = preselect.coerceIn(0, choices.size - 1)
        optionsFace = if (emoji) EmojiFont.typeface else Typeface.DEFAULT
        textPaint.typeface = optionsFace
        textPaint.textSize = dp(22f)
        optionWidths = FloatArray(choices.size) { i -> max(dp(34f), textPaint.measureText(choices[i]) + dp(12f)) }
        val w = optionWidths.sum() + (choices.size - 1) * dp(2f) + 2 * dp(4f)
        val h = dp(44f) + 2 * dp(4f)
        val left = (key.centerX() - optionWidths[0] / 2f - dp(4f)).coerceIn(dp(2f), max(dp(2f), width - w - dp(2f)))
        val top = max(0f, key.top - dp(6f) - h)
        optionsRect.set(left, top, left + w, top + h)
        invalidate()
    }

    fun selectAt(x: Float) {
        if (options.isEmpty()) return
        var right = optionsRect.left + dp(4f)
        var i = 0
        while (i < options.size - 1) {
            right += optionWidths[i]
            if (x < right + dp(1f)) break
            right += dp(2f)
            i++
        }
        if (i != selected) {
            selected = i
            invalidate()
        }
    }

    fun selectedOption(): String? = options.getOrNull(selected)

    /** A vertical menu next to [anchor]: above it if there is room, else below. Nothing selected yet. */
    fun showMenu(anchor: RectF, m: Menu) {
        ensureSoftwareLayer()
        menu = m
        menuSelected = -1
        pinned = null
        textPaint.typeface = Typeface.DEFAULT
        textPaint.textSize = dp(12f)
        menuVerbW = max(dp(30f), m.items.maxOfOrNull { textPaint.measureText(it.verb) } ?: 0f)
        val titleW = m.title?.let { textPaint.measureText(it) + dp(28f) } ?: 0f
        textPaint.textSize = dp(15f)
        val textW = m.items.maxOfOrNull { textPaint.measureText(it.text) } ?: 0f
        val w = max(max(dp(160f), titleW), dp(4f) + dp(10f) + menuVerbW + dp(10f) + textW + dp(14f))
            .coerceAtMost(max(dp(160f), width - dp(8f)))
        val h = titleHeight(m) + m.items.size * ITEM_DP * density + dp(8f)
        var top = anchor.top - dp(6f) - h
        if (top < 0f) top = anchor.bottom + dp(6f)
        if (top + h > height) top = max(0f, height - h)
        val left = anchor.left.coerceIn(dp(4f), max(dp(4f), width - w - dp(4f)))
        menuRect.set(left, top, left + w, top + h)
        invalidate()
    }

    private fun titleHeight(m: Menu) = if (m.title != null) dp(26f) else 0f

    fun selectMenuAt(x: Float, y: Float) {
        val i = menuIndexAt(x, y)
        if (i != menuSelected) {
            menuSelected = i
            invalidate()
        }
    }

    private fun menuIndexAt(x: Float, y: Float): Int {
        val m = menu ?: return -1
        if (x < menuRect.left - dp(12f) || x > menuRect.right + dp(12f)) return -1
        val top = menuRect.top + dp(4f) + titleHeight(m)
        if (y < top) return -1
        val i = ((y - top) / (ITEM_DP * density)).toInt()
        return if (i in m.items.indices) i else -1
    }

    fun selectedMenuItem(): Int = menuSelected

    /** Keeps the menu up after the finger left it: the next tap picks an item or, elsewhere, closes it. */
    fun pinMenu(onPick: (Int) -> Unit) {
        if (menu == null) return
        pinned = onPick
        menuSelected = -1
        invalidate()
    }

    @SuppressLint("ClickableViewAccessibility")
    override fun onTouchEvent(ev: MotionEvent): Boolean {
        val pick = pinned ?: return false
        when (ev.actionMasked) {
            MotionEvent.ACTION_DOWN, MotionEvent.ACTION_MOVE -> selectMenuAt(ev.x, ev.y)
            MotionEvent.ACTION_UP -> {
                val i = menuIndexAt(ev.x, ev.y)
                hideAll()
                if (i >= 0) pick(i)
            }
            MotionEvent.ACTION_CANCEL -> hideAll()
        }
        return true
    }

    fun hideAll() {
        val hadMenu = menu != null
        if (previewRect == null && options.isEmpty() && menu == null) {
            if (layerType != LAYER_TYPE_NONE) setLayerType(LAYER_TYPE_NONE, null)
            return
        }
        previewRect = null
        options = emptyList()
        menu = null
        pinned = null
        menuSelected = -1
        if (layerType != LAYER_TYPE_NONE) setLayerType(LAYER_TYPE_NONE, null)
        invalidate()
        if (hadMenu) onMenuDismissed?.invoke()
    }

    override fun onDraw(canvas: Canvas) {
        val radius = dp(theme.radiusDp)
        previewRect?.let { rect ->
            drawBubble(canvas, rect, radius)
            textPaint.typeface = previewFace
            textPaint.textSize = dp(30f)
            val tw = textPaint.measureText(previewText)
            val room = rect.width() - dp(10f)
            if (tw > room && tw > 0f) textPaint.textSize *= room / tw
            textPaint.color = theme.text
            drawCentered(canvas, previewText, rect.centerX(), rect.centerY())
        }
        if (options.isNotEmpty()) {
            drawBubble(canvas, optionsRect, radius)
            val cellH = dp(44f)
            val pillRadius = dp(theme.pillRadiusDp)
            textPaint.typeface = optionsFace
            textPaint.textSize = dp(22f)
            var left = optionsRect.left + dp(4f)
            for ((i, s) in options.withIndex()) {
                val cell = RectF(left, optionsRect.top + dp(4f), left + optionWidths[i], optionsRect.top + dp(4f) + cellH)
                if (i == selected) {
                    paint.color = theme.pillBg
                    canvas.drawRoundRect(cell, pillRadius, pillRadius, paint)
                }
                textPaint.color = if (i == selected) theme.pillText else theme.text
                drawCentered(canvas, s, cell.centerX(), cell.centerY())
                left += optionWidths[i] + dp(2f)
            }
        }
        menu?.let { drawMenu(canvas, it, radius) }
    }

    private fun drawMenu(canvas: Canvas, m: Menu, radius: Float) {
        drawBubble(canvas, menuRect, radius)
        textPaint.typeface = Typeface.DEFAULT
        textPaint.textAlign = Paint.Align.LEFT
        var y = menuRect.top + dp(4f)
        m.title?.let { title ->
            textPaint.textSize = dp(12f)
            textPaint.color = theme.muted
            val fm = textPaint.fontMetrics
            canvas.drawText(ellipsize(title, menuRect.width() - dp(24f)), menuRect.left + dp(14f), y + dp(13f) - (fm.ascent + fm.descent) / 2f, textPaint)
            y += titleHeight(m)
        }
        val itemH = ITEM_DP * density
        val pillRadius = dp(theme.pillRadiusDp)
        for ((i, item) in m.items.withIndex()) {
            val cell = RectF(menuRect.left + dp(4f), y, menuRect.right - dp(4f), y + itemH)
            if (i == menuSelected) {
                paint.color = theme.fn
                canvas.drawRoundRect(cell, pillRadius, pillRadius, paint)
            }
            textPaint.textSize = dp(12f)
            textPaint.color = theme.muted
            var fm = textPaint.fontMetrics
            canvas.drawText(item.verb, cell.left + dp(10f), cell.centerY() - (fm.ascent + fm.descent) / 2f, textPaint)
            textPaint.textSize = dp(15f)
            textPaint.color = theme.text
            fm = textPaint.fontMetrics
            val x = cell.left + dp(10f) + menuVerbW + dp(10f)
            canvas.drawText(ellipsize(item.text, cell.right - x - dp(6f)), x, cell.centerY() - (fm.ascent + fm.descent) / 2f, textPaint)
            y += itemH
        }
        textPaint.textAlign = Paint.Align.CENTER
    }

    private fun ellipsize(text: String, room: Float): String {
        if (textPaint.measureText(text) <= room) return text
        var end = text.length
        while (end > 1 && textPaint.measureText(text, 0, end) + textPaint.measureText("…") > room) end--
        return text.substring(0, end) + "…"
    }

    /** Centres [text] on (cx, cy); full-width punctuation by its ink, as on the keys. */
    private fun drawCentered(canvas: Canvas, text: String, cx: Float, cy: Float) {
        val fm = textPaint.fontMetrics
        val baseline = cy - (fm.ascent + fm.descent) / 2f
        if (isFullWidthPunctuation(text)) {
            textPaint.textAlign = Paint.Align.LEFT
            textPaint.getTextBounds(text, 0, text.length, bounds)
            canvas.drawText(text, cx - bounds.exactCenterX(), baseline, textPaint)
            textPaint.textAlign = Paint.Align.CENTER
        } else {
            canvas.drawText(text, cx, baseline, textPaint)
        }
    }

    private fun drawBubble(canvas: Canvas, rect: RectF, radius: Float) {
        paint.style = Paint.Style.FILL
        paint.color = theme.key
        paint.setShadowLayer(dp(9f), 0f, dp(4f), theme.popupShadow)
        canvas.drawRoundRect(rect, radius, radius, paint)
        paint.clearShadowLayer()
        paint.style = Paint.Style.STROKE
        paint.strokeWidth = dp(theme.keyBorderWidthDp)
        paint.color = theme.popupBorder
        canvas.drawRoundRect(rect, radius, radius, paint)
        paint.style = Paint.Style.FILL
    }

    /** Where [view]'s own coordinates land in this overlay. */
    fun offsetOf(view: View): kotlin.Pair<Float, Float> {
        val a = IntArray(2)
        val b = IntArray(2)
        view.getLocationInWindow(a)
        getLocationInWindow(b)
        return (a[0] - b[0]).toFloat() to (a[1] - b[1]).toFloat()
    }

    private companion object {
        const val ITEM_DP = 36f
    }
}
