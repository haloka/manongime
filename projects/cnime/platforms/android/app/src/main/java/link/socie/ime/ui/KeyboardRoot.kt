package link.socie.ime.ui

import android.annotation.SuppressLint
import android.content.Context
import android.view.View
import android.widget.FrameLayout
import android.widget.LinearLayout
import androidx.core.view.ViewCompat
import androidx.core.view.WindowInsetsCompat
import link.socie.ime.security.ClipboardEntry

/** The whole input view: top bar, then the keys, expanded candidates or clipboard panel, with overlay on top. */
@SuppressLint("ViewConstructor")
class KeyboardRoot(
    context: Context,
    keyListener: KeyboardView.Listener,
    barListener: TopBar.Listener,
    panelListener: CandidatePanel.Listener,
    clipboardListener: ClipboardPanel.Listener,
) : FrameLayout(context) {

    val topBar = TopBar(context, barListener)
    val keyboard = KeyboardView(context, keyListener)
    val panel = CandidatePanel(context, panelListener)
    val clipboardPanel = ClipboardPanel(context, clipboardListener)
    val overlay = PopupOverlay(context)
    private val column = LinearLayout(context)
    private val body = FrameLayout(context)

    init {
        column.orientation = LinearLayout.VERTICAL
        column.addView(topBar, LinearLayout.LayoutParams(LinearLayout.LayoutParams.MATCH_PARENT, LinearLayout.LayoutParams.WRAP_CONTENT))
        body.addView(keyboard, LayoutParams(LayoutParams.MATCH_PARENT, LayoutParams.WRAP_CONTENT))
        val defaultPanelH = (224 * resources.displayMetrics.density).toInt()
        body.addView(panel, LayoutParams(LayoutParams.MATCH_PARENT, defaultPanelH))
        body.addView(clipboardPanel, LayoutParams(LayoutParams.MATCH_PARENT, defaultPanelH))
        panel.visibility = View.GONE
        clipboardPanel.visibility = View.GONE
        column.addView(body, LinearLayout.LayoutParams(LinearLayout.LayoutParams.MATCH_PARENT, LinearLayout.LayoutParams.WRAP_CONTENT))
        addView(column, LayoutParams(LayoutParams.MATCH_PARENT, LayoutParams.WRAP_CONTENT))
        addView(overlay, LayoutParams(LayoutParams.MATCH_PARENT, LayoutParams.MATCH_PARENT))
        ViewCompat.setOnApplyWindowInsetsListener(this) { _, insets ->
            val bars = insets.getInsets(WindowInsetsCompat.Type.navigationBars() or WindowInsetsCompat.Type.displayCutout())
            column.setPadding(bars.left, 0, bars.right, bars.bottom)
            insets
        }
        keyboard.overlay = overlay
        panel.popups = overlay
        clipboardPanel.popups = overlay
    }

    fun applyTheme(t: KeyboardTheme) {
        setBackgroundColor(t.board)
        topBar.applyTheme(t)
        keyboard.theme = t
        panel.applyTheme(t)
        clipboardPanel.applyTheme(t)
        overlay.theme = t
    }

    /** Shows [layout]; the keys keep their size underneath the panels so nothing jumps. */
    fun showKeys(layout: KeyboardLayout) {
        panel.cancelTouch()
        clipboardPanel.cancelTouch()
        keyboard.layout = layout
        keyboard.visibility = View.VISIBLE
        panel.visibility = View.GONE
        clipboardPanel.visibility = View.GONE
    }

    fun cancelAllTouches() {
        topBar.cancelCandidateStripInteraction()
        keyboard.cancelTouch()
        panel.cancelTouch()
        clipboardPanel.cancelTouch()
        overlay.hideAll()
    }

    /** Landscape: compact top bar, keys and panels, so the keyboard takes about half the screen. */
    fun setCompact(compact: Boolean) {
        topBar.setCompact(compact)
        keyboard.compact = compact
        panel.compact = compact
        clipboardPanel.compact = compact
    }

    /** User height scale (紧凑 / 标准 / 舒适). */
    fun setHeightScale(scale: Float) {
        keyboard.heightScale = scale
    }

    fun showPanel(items: List<TopBar.Candidate>, ruby: List<String?>?, resetScroll: Boolean = true) {
        topBar.cancelCandidateStripInteraction()
        keyboard.cancelTouch()
        clipboardPanel.cancelTouch()
        keyboard.visibility = View.INVISIBLE
        clipboardPanel.visibility = View.GONE
        val keysHeight = keyboard.keysHeightPx().takeIf { it > 0 } ?: (224 * resources.displayMetrics.density).toInt()
        if (panel.layoutParams.height != keysHeight) {
            panel.layoutParams = LayoutParams(LayoutParams.MATCH_PARENT, keysHeight)
        }
        panel.setCandidates(items, ruby, resetScroll)
        panel.visibility = View.VISIBLE
    }

    fun showT9Panel(state: CandidatePanel.T9ExpandedState, resetScroll: Boolean = true) {
        topBar.cancelCandidateStripInteraction()
        keyboard.cancelTouch()
        clipboardPanel.cancelTouch()
        keyboard.visibility = View.INVISIBLE
        clipboardPanel.visibility = View.GONE
        val keysHeight = keyboard.keysHeightPx().takeIf { it > 0 } ?: (224 * resources.displayMetrics.density).toInt()
        if (panel.layoutParams.height != keysHeight) {
            panel.layoutParams = LayoutParams(LayoutParams.MATCH_PARENT, keysHeight)
        }
        panel.setT9ExpandedState(state, resetScroll)
        panel.visibility = View.VISIBLE
    }

    fun showClipboardPanel(entries: List<ClipboardEntry>) {
        keyboard.cancelTouch()
        panel.cancelTouch()
        keyboard.visibility = View.INVISIBLE
        panel.visibility = View.GONE
        val keysHeight = keyboard.keysHeightPx().takeIf { it > 0 } ?: (224 * resources.displayMetrics.density).toInt()
        if (clipboardPanel.layoutParams.height != keysHeight) {
            clipboardPanel.layoutParams = LayoutParams(LayoutParams.MATCH_PARENT, keysHeight)
        }
        clipboardPanel.setEntries(entries)
        clipboardPanel.visibility = View.VISIBLE
    }
}
