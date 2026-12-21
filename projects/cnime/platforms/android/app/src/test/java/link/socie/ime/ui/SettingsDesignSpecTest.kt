package link.socie.ime.ui

import kotlin.math.pow
import org.junit.Assert.assertEquals
import org.junit.Assert.assertTrue
import org.junit.Test

class SettingsDesignSpecTest {

    private fun relativeLuminance(argb: Int): Double {
        fun channel(c: Int): Double {
            val s = (c and 0xFF) / 255.0
            return if (s <= 0.03928) s / 12.92 else ((s + 0.055) / 1.055).pow(2.4)
        }
        val r = channel(argb shr 16)
        val g = channel(argb shr 8)
        val b = channel(argb)
        return 0.2126 * r + 0.7152 * g + 0.0722 * b
    }

    private fun contrastRatio(fg: Int, bg: Int): Double {
        val l1 = relativeLuminance(fg)
        val l2 = relativeLuminance(bg)
        val hi = maxOf(l1, l2)
        val lo = minOf(l1, l2)
        return (hi + 0.05) / (lo + 0.05)
    }

    @Test
    fun skinCatalogCoversAllFiveSkinsExactlyOnce() {
        val ids = SettingsSkinCatalog.ITEMS.map { it.skinId }
        assertEquals(Skins.NAMES.size, ids.size)
        assertEquals((0 until Skins.NAMES.size).toSet(), ids.toSet())
        assertEquals(2, SettingsSkinCatalog.ITEMS.count { it.featured })
        assertEquals(3, SettingsSkinCatalog.ITEMS.count { !it.featured })
        for (dark in listOf(false, true)) {
            for (meta in SettingsSkinCatalog.ITEMS) {
                val swatches = SettingsSkinCatalog.swatchesFor(meta.skinId, dark)
                assertTrue("skin ${meta.skinId} swatches should be >= 3", swatches.size >= 3)
            }
        }
    }

    @Test
    fun lightAndDarkPalettesMeetContrastBaseline() {
        for (p in listOf(SettingsPalette.LIGHT, SettingsPalette.DARK)) {
            val inkOnCard = contrastRatio(p.ink, p.cardBg)
            assertTrue("ink/cardBg contrast=$inkOnCard", inkOnCard >= 10.0)
            val mutedOnCard = contrastRatio(p.inkMuted, p.cardBg)
            assertTrue("muted/cardBg contrast=$mutedOnCard", mutedOnCard >= 4.5)
            val okContrast = contrastRatio(p.okFg, p.okBg)
            assertTrue("okFg/okBg contrast=$okContrast", okContrast >= 4.5)
            val accentOnFillContrast = contrastRatio(p.accentOnFill, p.accent)
            // Large/bold pill CTA label contrast (>= 3.0 WCAG AA Large / UI component)
            assertTrue("accentOnFill/accent contrast=$accentOnFillContrast", accentOnFillContrast >= 3.2)
        }
    }
}
