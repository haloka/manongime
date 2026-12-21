package link.socie.ime.ui

/**
 * Optional macaron role colours used by the hand-drawn pastel skin (`Skins.PASTEL`).
 * Null on the four classic desktop-matched skins so their behaviour stays unchanged.
 */
data class PastelPalette(
    val skyBg: Int,
    val skyFg: Int,
    val skyPressed: Int,
    val apricotBg: Int,
    val apricotFg: Int,
    val apricotPressed: Int,
    val sageBg: Int,
    val sageFg: Int,
    val sagePressed: Int,
    val coralBg: Int,
    val coralFg: Int,
    val coralPressed: Int,
)

/**
 * One skin in one light/dark tone. Colours come from the desktop skins
 * (`ime-preferences-windows/src/skins.rs`) so the phone keyboard and the PC candidate window match,
 * plus mobile-first skins such as `软糖手绘`.
 */
data class KeyboardTheme(
    val board: Int,
    val key: Int,
    val fn: Int,
    val pressed: Int,
    val text: Int,
    val icon: Int,
    val muted: Int,
    val preedit: Int,
    val sep: Int,
    /** Colour of a 1 dp shadow under each key, or null for none. */
    val keyShadow: Int?,
    /** Colour of a 1 dp highlight along the top of each key, or null for none. */
    val keyHighlight: Int?,
    /** Colour of a key outline, or null for none. */
    val keyBorder: Int?,
    val radiusDp: Float,
    val pillRadiusDp: Float,
    val pillBg: Int,
    val pillText: Int,
    val accent: Int,
    val accentText: Int,
    /** Status dots: connected and fast, connected but slow, not connected or timed out. */
    val ok: Int,
    val warn: Int,
    val off: Int,
    val popupShadow: Int,
    val popupBorder: Int,
    val dark: Boolean,
    /** Stroke width for [keyBorder] (dp). */
    val keyBorderWidthDp: Float = 1f,
    /** Draw [keyBorder] around accent/role keys, toolbar pills and candidate chips as well. */
    val borderAllKeys: Boolean = false,
    /** Larger outer corner radius (dp) for the four organic corner pebble keys, or null for uniform. */
    val cornerBoostRadiusDp: Float? = null,
    /** Subtle bottom shadow (2 dp) drawn only on organic corner pebble keys, or null for none. */
    val cornerKeyShadow: Int? = null,
    /** Centre top sub-hints above letter labels (and digits above T9 letter groups). */
    val centeredTopHints: Boolean = false,
    /** Draw a centred capsule pill inside the spacebar instead of text when non-null. */
    val spacePillColor: Int? = null,
    /** Wrap the T9 left scrolling rail inside a single bordered card when non-null. */
    val t9RailCardBg: Int? = null,
    /** Per-role macaron pastel fills for `Skins.PASTEL`, or null for standard fn/accent colours. */
    val pastel: PastelPalette? = null,
)

object Skins {
    const val COSMIC = 0
    const val PLAIN = 1
    const val FROST = 2
    const val INK = 3
    const val PASTEL = 4
    val NAMES = listOf("奶油宇宙", "素色", "霜蓝", "墨白", "软糖手绘")

    fun of(skin: Int, dark: Boolean): KeyboardTheme = when (skin) {
        PLAIN -> if (dark) PLAIN_DARK else PLAIN_LIGHT
        FROST -> if (dark) FROST_DARK else FROST_LIGHT
        INK -> if (dark) INK_DARK else INK_LIGHT
        PASTEL -> if (dark) PASTEL_DARK else PASTEL_LIGHT
        else -> if (dark) COSMIC_DARK else COSMIC_LIGHT
    }

    private fun c(rgb: Long): Int = (0xFF000000L or rgb).toInt()
    private fun a(argb: Long): Int = argb.toInt()

    private val COSMIC_LIGHT = KeyboardTheme(
        board = c(0xF3E8D0), key = c(0xFFFDF8), fn = c(0xE8D9B9), pressed = c(0xE8D9B9),
        text = c(0x2B211A), icon = c(0x5C4A3A), muted = c(0x7B5F44), preedit = c(0x7B5F44), sep = c(0xE2D1AC),
        keyShadow = c(0xD5C095), keyHighlight = null, keyBorder = null,
        radiusDp = 7f, pillRadiusDp = 8f, pillBg = c(0x3565A6), pillText = c(0xFFFFFF),
        accent = c(0x3565A6), accentText = c(0xFFFFFF),
        ok = c(0x2E7D4F), warn = c(0xA86A08), off = c(0xA08E78),
        popupShadow = a(0x2E3C280A), popupBorder = c(0xE2D1AC), dark = false,
    )
    private val COSMIC_DARK = KeyboardTheme(
        board = c(0x121521), key = c(0x272D3F), fn = c(0x1C2130), pressed = c(0x363D55),
        text = c(0xF2E9DA), icon = c(0xCFC7B8), muted = c(0x9AA1B5), preedit = c(0xDCCFAE), sep = c(0x2D3348),
        keyShadow = c(0x080A10), keyHighlight = c(0x353C52), keyBorder = null,
        radiusDp = 7f, pillRadiusDp = 8f, pillBg = c(0xF2E9DA), pillText = c(0x1B1F2C),
        accent = c(0xF2E9DA), accentText = c(0x1B1F2C),
        ok = c(0x5CC08A), warn = c(0xF1B43C), off = c(0x5E6478),
        popupShadow = a(0x80000000), popupBorder = c(0x363D55), dark = true,
    )
    private val PLAIN_LIGHT = KeyboardTheme(
        board = c(0xECEAE6), key = c(0xFFFFFF), fn = c(0xDCDAD5), pressed = c(0xDCDAD5),
        text = c(0x282827), icon = c(0x424241), muted = c(0x62605D), preedit = c(0x4A4947), sep = c(0xDAD8D5),
        keyShadow = c(0xC6C3BE), keyHighlight = null, keyBorder = null,
        radiusDp = 7f, pillRadiusDp = 8f, pillBg = c(0xE1E8F4), pillText = c(0x282827),
        accent = c(0x3A3A39), accentText = c(0xFFFFFF),
        ok = c(0x2E7D4F), warn = c(0x9A5B00), off = c(0xA3A09B),
        popupShadow = a(0x29000000), popupBorder = c(0xDAD8D5), dark = false,
    )
    private val PLAIN_DARK = KeyboardTheme(
        board = c(0x1A1A1A), key = c(0x3A3A39), fn = c(0x2A2A29), pressed = c(0x4A4A48),
        text = c(0xF2EFEA), icon = c(0xD8D5D0), muted = c(0xACAAA5), preedit = c(0xE2DFDA), sep = c(0x383837),
        keyShadow = c(0x0C0C0C), keyHighlight = c(0x4B4B49), keyBorder = null,
        radiusDp = 7f, pillRadiusDp = 8f, pillBg = c(0x373F4F), pillText = c(0xF2EFEA),
        accent = c(0xE2DFDA), accentText = c(0x262626),
        ok = c(0x5CC08A), warn = c(0xE0A040), off = c(0x6A6866),
        popupShadow = a(0x80000000), popupBorder = c(0x4D4D4C), dark = true,
    )
    private val FROST_LIGHT = KeyboardTheme(
        board = c(0xE6EDF7), key = c(0xFFFFFF), fn = c(0xD5E0EF), pressed = c(0xD5E2F7),
        text = c(0x101C2E), icon = c(0x3B4B62), muted = c(0x5A6B83), preedit = c(0x24467F), sep = c(0xC5D3E6),
        keyShadow = null, keyHighlight = null, keyBorder = c(0xC5D3E6),
        radiusDp = 4f, pillRadiusDp = 3f, pillBg = c(0x1D4FBF), pillText = c(0xFFFFFF),
        accent = c(0x1D4FBF), accentText = c(0xFFFFFF),
        ok = c(0x1E7F5C), warn = c(0xB26A00), off = c(0x9AA8BD),
        popupShadow = a(0x29101C2E), popupBorder = c(0xBCCBE0), dark = false,
    )
    private val FROST_DARK = KeyboardTheme(
        board = c(0x0B111B), key = c(0x1A2538), fn = c(0x121B2A), pressed = c(0x22355C),
        text = c(0xE6EEF9), icon = c(0xB7C5D9), muted = c(0x8C9DB6), preedit = c(0xA9C4F2), sep = c(0x233250),
        keyShadow = null, keyHighlight = c(0x243352), keyBorder = c(0x2D3E5A),
        radiusDp = 4f, pillRadiusDp = 3f, pillBg = c(0x2A62D6), pillText = c(0xFFFFFF),
        accent = c(0x2A62D6), accentText = c(0xFFFFFF),
        ok = c(0x4CC290), warn = c(0xE8A23A), off = c(0x4A5A74),
        popupShadow = a(0x80000000), popupBorder = c(0x2D3E5A), dark = true,
    )
    private val INK_LIGHT = KeyboardTheme(
        board = c(0xECEAE3), key = c(0xF7F6F2), fn = c(0xE0DDD5), pressed = c(0xD9D6CD),
        text = c(0x1D1C1A), icon = c(0x3A3835), muted = c(0x6E6A62), preedit = c(0x4A4741), sep = c(0xD2CFC7),
        keyShadow = null, keyHighlight = null, keyBorder = c(0xC2BEB4),
        radiusDp = 1f, pillRadiusDp = 1f, pillBg = c(0x1D1C1A), pillText = c(0xF5F4F0),
        accent = c(0x1D1C1A), accentText = c(0xF5F4F0),
        ok = c(0x1D1C1A), warn = c(0xC8421F), off = c(0xB5B1A8),
        popupShadow = a(0x24000000), popupBorder = c(0x1D1C1A), dark = false,
    )
    private val INK_DARK = KeyboardTheme(
        board = c(0x11100F), key = c(0x22201D), fn = c(0x191816), pressed = c(0x3A3733),
        text = c(0xECE9E1), icon = c(0xC9C5BB), muted = c(0xA29E95), preedit = c(0xC4C0B6), sep = c(0x34322E),
        keyShadow = null, keyHighlight = c(0x2E2B27), keyBorder = c(0x3A3733),
        radiusDp = 1f, pillRadiusDp = 1f, pillBg = c(0xECE9E1), pillText = c(0x1A1917),
        accent = c(0xECE9E1), accentText = c(0x1A1917),
        ok = c(0xECE9E1), warn = c(0xFF7A4D), off = c(0x5A574F),
        popupShadow = a(0x80000000), popupBorder = c(0x5A574F), dark = true,
    )
    private val PASTEL_LIGHT = KeyboardTheme(
        board = c(0xECEAED), key = c(0xFFFFFF), fn = c(0xF5F4F7), pressed = c(0xE3E1E7),
        text = c(0x1E1E22), icon = c(0x232226), muted = c(0x7B7A82), preedit = c(0x3D5E7A), sep = c(0xD9D6DD),
        keyShadow = null, keyHighlight = null, keyBorder = c(0x232226),
        radiusDp = 12f, pillRadiusDp = 9f, pillBg = c(0xF28E8E), pillText = c(0x2B1010),
        accent = c(0xF28E8E), accentText = c(0x4F1515),
        ok = c(0x265C3A), warn = c(0x9A5B00), off = c(0x7B7A82),
        popupShadow = a(0x29232226), popupBorder = c(0x232226), dark = false,
        keyBorderWidthDp = 1.5f,
        borderAllKeys = true,
        cornerBoostRadiusDp = 22f,
        cornerKeyShadow = a(0x26232226),
        centeredTopHints = true,
        spacePillColor = c(0xE4E4E4),
        t9RailCardBg = c(0xFFFFFF),
        pastel = PastelPalette(
            skyBg = c(0xA6CFED), skyFg = c(0x1E3F57), skyPressed = c(0x8EC0E5),
            apricotBg = c(0xFAD9A4), apricotFg = c(0x7D4F1D), apricotPressed = c(0xF0C580),
            sageBg = c(0xC1D3A9), sageFg = c(0x1E2618), sagePressed = c(0xAFC492),
            coralBg = c(0xF28E8E), coralFg = c(0x4F1515), coralPressed = c(0xE67575),
        ),
    )
    private val PASTEL_DARK = KeyboardTheme(
        board = c(0x1B1A1F), key = c(0x2A2931), fn = c(0x232229), pressed = c(0x3A3844),
        text = c(0xF3F1F6), icon = c(0xE5E2EC), muted = c(0xA3A0AE), preedit = c(0x9BC7E8), sep = c(0x383642),
        keyShadow = null, keyHighlight = null, keyBorder = c(0x0E0D12),
        radiusDp = 12f, pillRadiusDp = 9f, pillBg = c(0x8A4244), pillText = c(0xFFE4E4),
        accent = c(0x8A4244), accentText = c(0xFFE4E4),
        ok = c(0x5CC08A), warn = c(0xE8A23A), off = c(0x6E6C7A),
        popupShadow = a(0x80000000), popupBorder = c(0x4B4958), dark = true,
        keyBorderWidthDp = 1.5f,
        borderAllKeys = true,
        cornerBoostRadiusDp = 22f,
        cornerKeyShadow = a(0x55000000),
        centeredTopHints = true,
        spacePillColor = c(0x474552),
        t9RailCardBg = c(0x2A2931),
        pastel = PastelPalette(
            skyBg = c(0x3A5E7A), skyFg = c(0xDDF0FF), skyPressed = c(0x4A7394),
            apricotBg = c(0x7A5C35), apricotFg = c(0xFFEBCC), apricotPressed = c(0x916E41),
            sageBg = c(0x485E3B), sageFg = c(0xE3F2D6), sagePressed = c(0x587349),
            coralBg = c(0x8A4244), coralFg = c(0xFFE4E4), coralPressed = c(0xA14F52),
        ),
    )
}
