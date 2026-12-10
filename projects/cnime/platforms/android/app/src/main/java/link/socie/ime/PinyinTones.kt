package link.socie.ime

import android.content.Context

/**
 * Tone-marked pinyin and zhuyin (bopomofo) for candidates, from `assets/pinyin/readings.txt`
 * (built from mozillazg/pinyin-data, MIT, by tools/gen_symbol_assets.py). A character with several
 * readings takes the one that matches the syllable the user typed, so 重 is chóng in chongqing
 * and zhòng in zhongyao.
 */
object PinyinTones {

    @Volatile private var readings: Map<Char, List<String>>? = null

    private fun table(context: Context): Map<Char, List<String>> {
        readings?.let { return it }
        synchronized(this) {
            readings?.let { return it }
            val map = HashMap<Char, List<String>>(30_000)
            runCatching {
                context.assets.open("pinyin/readings.txt").bufferedReader(Charsets.UTF_8).useLines { lines ->
                    lines.forEach { line ->
                        val tab = line.indexOf('\t')
                        if (tab == 1) map[line[0]] = line.substring(2).split(',')
                    }
                }
            }
            readings = map
            return map
        }
    }

    /** Loads the table ahead of first use (it takes a moment); safe from any thread. */
    fun preload(context: Context) {
        table(context)
    }

    /**
     * Tone-marked pinyin for [text], one syllable per Han character; [typed] are the toneless
     * syllables the user typed, in order. Null if a character has no reading.
     */
    fun pinyin(context: Context, text: String, typed: List<String>): List<String>? {
        val map = table(context)
        val out = ArrayList<String>()
        var i = 0
        for (ch in text) {
            val options = map[ch] ?: return null
            val want = typed.getOrNull(i)
            out += options.firstOrNull { want != null && toneless(it) == want } ?: options.first()
            i++
        }
        return out.ifEmpty { null }
    }

    /** ā → a, ǚ → v: how a syllable is typed on the keyboard. */
    fun toneless(syllable: String): String = buildString {
        for (ch in syllable) append(TONELESS[ch] ?: ch)
    }

    /** One tone-marked pinyin syllable in zhuyin: zhōng → ㄓㄨㄥ, guó → ㄍㄨㄛˊ. */
    fun zhuyin(syllable: String): String {
        var tone = 5
        for (ch in syllable) TONE_OF[ch]?.let { tone = it }
        var s = toneless(syllable).replace('v', 'ü')
        if (s == "er") return "ㄦ" + TONE_MARK[tone]
        s = when {
            s.startsWith("yu") -> "ü" + s.substring(2)
            s.startsWith("yi") -> "i" + s.substring(2)
            s.startsWith("y") -> "i" + s.substring(1)
            s.startsWith("wu") -> "u" + s.substring(2)
            s.startsWith("w") -> "u" + s.substring(1)
            else -> s
        }
        val initial = INITIALS.firstOrNull { s.startsWith(it.first) }
        var final = if (initial != null) s.substring(initial.first.length) else s
        val ini = initial?.second ?: ""
        if (initial != null && initial.first in listOf("j", "q", "x") && final.startsWith("u")) {
            final = "ü" + final.substring(1)
        }
        val fin = when {
            final.isEmpty() -> ""
            final == "i" && initial != null && initial.first in BUZZING -> ""
            else -> FINALS[final] ?: final
        }
        return if (tone == 5) "˙" + ini + fin else ini + fin + TONE_MARK[tone]
    }

    private val TONELESS: Map<Char, Char> = buildMap {
        "āáǎà".forEach { put(it, 'a') }
        "ēéěèêếề".forEach { put(it, 'e') }
        "īíǐì".forEach { put(it, 'i') }
        "ōóǒò".forEach { put(it, 'o') }
        "ūúǔù".forEach { put(it, 'u') }
        "üǖǘǚǜ".forEach { put(it, 'v') }
        "ńňǹ".forEach { put(it, 'n') }
        put('ḿ', 'm')
    }

    private val TONE_OF: Map<Char, Int> = buildMap {
        "āēīōūǖ".forEach { put(it, 1) }
        "áéíóúǘńḿế".forEach { put(it, 2) }
        "ǎěǐǒǔǚň".forEach { put(it, 3) }
        "àèìòùǜǹề".forEach { put(it, 4) }
    }

    private val TONE_MARK = arrayOf("", "", "ˊ", "ˇ", "ˋ", "")

    private val BUZZING = setOf("zh", "ch", "sh", "r", "z", "c", "s")

    private val INITIALS = listOf(
        "zh" to "ㄓ", "ch" to "ㄔ", "sh" to "ㄕ", "b" to "ㄅ", "p" to "ㄆ", "m" to "ㄇ", "f" to "ㄈ",
        "d" to "ㄉ", "t" to "ㄊ", "n" to "ㄋ", "l" to "ㄌ", "g" to "ㄍ", "k" to "ㄎ", "h" to "ㄏ",
        "j" to "ㄐ", "q" to "ㄑ", "x" to "ㄒ", "r" to "ㄖ", "z" to "ㄗ", "c" to "ㄘ", "s" to "ㄙ",
    )

    private val FINALS = mapOf(
        "a" to "ㄚ", "o" to "ㄛ", "e" to "ㄜ", "ê" to "ㄝ", "ai" to "ㄞ", "ei" to "ㄟ", "ao" to "ㄠ", "ou" to "ㄡ",
        "an" to "ㄢ", "en" to "ㄣ", "ang" to "ㄤ", "eng" to "ㄥ", "ong" to "ㄨㄥ",
        "i" to "ㄧ", "ia" to "ㄧㄚ", "io" to "ㄧㄛ", "ie" to "ㄧㄝ", "iao" to "ㄧㄠ", "iu" to "ㄧㄡ", "iou" to "ㄧㄡ",
        "ian" to "ㄧㄢ", "in" to "ㄧㄣ", "iang" to "ㄧㄤ", "ing" to "ㄧㄥ", "iong" to "ㄩㄥ",
        "u" to "ㄨ", "ua" to "ㄨㄚ", "uo" to "ㄨㄛ", "uai" to "ㄨㄞ", "ui" to "ㄨㄟ", "uei" to "ㄨㄟ",
        "uan" to "ㄨㄢ", "un" to "ㄨㄣ", "uen" to "ㄨㄣ", "uang" to "ㄨㄤ", "ueng" to "ㄨㄥ",
        "ü" to "ㄩ", "üe" to "ㄩㄝ", "üan" to "ㄩㄢ", "ün" to "ㄩㄣ",
    )
}
