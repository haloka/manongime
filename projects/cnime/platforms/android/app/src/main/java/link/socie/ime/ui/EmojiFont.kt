package link.socie.ime.ui

import android.graphics.Typeface
import java.io.File

/**
 * The typeface the keyboard draws emoji with. Android 13 and later ship two emoji fonts: the
 * vector COLRv1 NotoColorEmoji.ttf, and the older bitmap NotoColorEmojiLegacy.ttf beside it. Some
 * phones draw the COLRv1 one only in part (on the SH-51C, 😃 shows its eyes and mouth but no face,
 * both in our settings page's text field and in the system Settings search box), so emoji here use
 * the bitmap one when it is there. Characters it lacks fall back to the system fonts as usual.
 */
object EmojiFont {
    val typeface: Typeface by lazy {
        val legacy = File("/system/fonts/NotoColorEmojiLegacy.ttf")
        val built = if (legacy.isFile) runCatching { Typeface.Builder(legacy).build() }.getOrNull() else null
        built ?: Typeface.DEFAULT
    }
}
