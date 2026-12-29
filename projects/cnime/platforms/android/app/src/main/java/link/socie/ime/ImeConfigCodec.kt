package link.socie.ime

/**
 * Pure-Kotlin custom phrase store and privacy-safe JSON configuration backup/restore codec.
 *
 * Uses a self-contained RFC-8259 JSON serializer/parser with zero Android runtime dependencies so
 * every round-trip, malformed-input, and security-exclusion invariant runs natively on the JVM.
 */
data class CustomPhrase(
    val abbr: String,
    val text: String,
    val rank: Int = 1,
)

object CustomPhraseStore {
    const val MAX_ENTRIES = 200
    const val MAX_ABBR_LEN = 24
    const val MAX_TEXT_LEN = 256
    const val MAX_RANK = 9
    private const val MAX_MATCHES = 5

    fun normalizeAbbr(raw: String): String {
        val sb = StringBuilder(raw.length.coerceAtMost(MAX_ABBR_LEN))
        for (ch in raw.trim().lowercase()) {
            if ((ch in 'a'..'z') || (ch in '0'..'9') || ch == '_') {
                sb.append(ch)
                if (sb.length >= MAX_ABBR_LEN) break
            }
        }
        return sb.toString()
    }

    fun normalizeText(raw: String): String {
        if (raw.isBlank()) return ""
        return if (raw.length <= MAX_TEXT_LEN) raw else raw.substring(0, MAX_TEXT_LEN)
    }

    fun upsert(
        existing: List<CustomPhrase>,
        abbr: String,
        text: String,
        rank: Int = 1,
    ): List<CustomPhrase> {
        val cleanAbbr = normalizeAbbr(abbr)
        val cleanText = normalizeText(text)
        if (cleanAbbr.isEmpty() || cleanText.isEmpty()) return existing
        val cleanRank = rank.coerceIn(1, MAX_RANK)
        val filtered = existing.filterNot { it.abbr == cleanAbbr && it.text == cleanText }
        val updated = (filtered + CustomPhrase(cleanAbbr, cleanText, cleanRank))
            .sortedWith(compareBy<CustomPhrase> { it.abbr }.thenBy { it.rank }.thenBy { it.text })
        return updated.take(MAX_ENTRIES)
    }

    fun remove(existing: List<CustomPhrase>, abbr: String, text: String): List<CustomPhrase> {
        val cleanAbbr = normalizeAbbr(abbr)
        return existing.filterNot { it.abbr == cleanAbbr && it.text == text }
    }

    fun matchExact(phrases: List<CustomPhrase>, rawPinyin: String): List<CustomPhrase> {
        if (phrases.isEmpty() || rawPinyin.isEmpty()) return emptyList()
        val key = rawPinyin.replace("'", "").lowercase()
        if (key.isEmpty()) return emptyList()
        return phrases
            .asSequence()
            .filter { it.abbr == key }
            .sortedBy { it.rank }
            .take(MAX_MATCHES)
            .toList()
    }

    fun letterToT9Digit(ch: Char): Char? = when (ch.lowercaseChar()) {
        'a', 'b', 'c' -> '2'
        'd', 'e', 'f' -> '3'
        'g', 'h', 'i' -> '4'
        'j', 'k', 'l' -> '5'
        'm', 'n', 'o' -> '6'
        'p', 'q', 'r', 's' -> '7'
        't', 'u', 'v' -> '8'
        'w', 'x', 'y', 'z' -> '9'
        else -> null
    }

    /**
     * Converts a purely alphabetic custom-phrase abbreviation (e.g. `anquantiaoshi` or `aqts`)
     * into its T9 digit key (`2678268426744` or `2787`). Returns `null` if [abbr] is empty or
     * contains digits/underscores/non-ASCII letters.
     */
    fun abbrToT9Digits(abbr: String): String? {
        if (abbr.isEmpty()) return null
        val sb = StringBuilder(abbr.length)
        for (ch in abbr) {
            val d = letterToT9Digit(ch) ?: return null
            sb.append(d)
        }
        return sb.toString()
    }

    /** Builds an O(1) T9 digit-key lookup index for [phrases], ordered by ascending [CustomPhrase.rank]. */
    fun buildT9Index(phrases: List<CustomPhrase>): Map<String, List<CustomPhrase>> {
        if (phrases.isEmpty()) return emptyMap()
        val grouped = HashMap<String, MutableList<CustomPhrase>>()
        for (phrase in phrases) {
            val digits = abbrToT9Digits(phrase.abbr) ?: continue
            grouped.getOrPut(digits) { ArrayList() }.add(phrase)
        }
        for (bucket in grouped.values) {
            bucket.sortWith(compareBy<CustomPhrase> { it.rank }.thenBy { it.abbr }.thenBy { it.text })
        }
        return grouped
    }

    /**
     * Direct T9 digit lookup for custom phrases (independent of Stage-0 T9 path recall), supporting
     * both full-pinyin abbreviations (`2678268426744` -> `anquantiaoshi`) and jianpin abbreviations
     * (`2787` -> `aqts`) as well as locked leading syllables (`["an"]` + `"78268426744"`) and
     * arbitrary-interval [constraints] on the unlocked digit segment.
     */
    fun matchT9(
        phrases: List<CustomPhrase>,
        lockedSyllables: List<String>,
        rawDigits: String,
        t9Index: Map<String, List<CustomPhrase>>? = null,
        constraints: List<T9Constraint> = emptyList(),
    ): List<CustomPhrase> {
        if (phrases.isEmpty()) return emptyList()
        val lockedPrefixBuilder = StringBuilder()
        val keyBuilder = StringBuilder()
        for (syl in lockedSyllables) {
            val clean = syl.trim().lowercase()
            if (clean.isEmpty()) continue
            val digits = abbrToT9Digits(clean) ?: return emptyList()
            lockedPrefixBuilder.append(clean)
            keyBuilder.append(digits)
        }
        for (ch in rawDigits) {
            when {
                ch in '2'..'9' -> keyBuilder.append(ch)
                ch == '\'' || ch == '-' || ch == '1' || ch.isWhitespace() -> Unit
                else -> return emptyList()
            }
        }
        val key = keyBuilder.toString()
        if (key.isEmpty()) return emptyList()
        val lockedPrefix = lockedPrefixBuilder.toString()
        val lockedOffset = lockedPrefix.length
        val bucket = if (t9Index != null) {
            t9Index[key] ?: return emptyList()
        } else {
            phrases.filter { abbrToT9Digits(it.abbr) == key }
        }
        if (bucket.isEmpty()) return emptyList()
        return bucket
            .asSequence()
            .filter { lockedPrefix.isEmpty() || it.abbr.startsWith(lockedPrefix, ignoreCase = true) }
            .filter { phrase ->
                if (constraints.isEmpty()) return@filter true
                val unlockedAbbr = phrase.abbr.substring(lockedOffset)
                constraints.all { c ->
                    c.startDigit >= 0 &&
                        c.endDigit > c.startDigit &&
                        c.endDigit <= unlockedAbbr.length &&
                        unlockedAbbr.substring(c.startDigit, c.endDigit).equals(c.syllable, ignoreCase = true)
                }
            }
            .sortedBy { it.rank }
            .take(MAX_MATCHES)
            .toList()
    }

    fun encodeJson(phrases: List<CustomPhrase>): String {
        val arr = phrases.take(MAX_ENTRIES).map { p ->
            linkedMapOf<String, Any?>(
                "abbr" to p.abbr,
                "text" to p.text,
                "rank" to p.rank.coerceIn(1, MAX_RANK),
            )
        }
        return MiniJson.encode(arr, pretty = false)
    }

    fun decodeJson(raw: String?): List<CustomPhrase> {
        if (raw.isNullOrBlank()) return emptyList()
        val parsed = runCatching { MiniJson.parse(raw) }.getOrNull() as? List<*> ?: return emptyList()
        var acc = emptyList<CustomPhrase>()
        for (item in parsed) {
            val map = item as? Map<*, *> ?: continue
            val abbr = map["abbr"] as? String ?: continue
            val text = map["text"] as? String ?: continue
            val rank = (map["rank"] as? Number)?.toInt() ?: 1
            acc = upsert(acc, abbr, text, rank)
        }
        return acc
    }
}

/**
 * Non-secret Android preferences & custom phrases included in JSON backup/restore.
 *
 * Security invariant (`SAFE-001`): P2P private keys/credentials, Keystore clipboard history,
 * encrypted user-learning snapshots, and opt-in cross-device clipboard sync are NEVER included.
 */
data class AndroidBackupData(
    val schema: String = AndroidSettingsBackup.SCHEMA_V1,
    val appVersion: String = "0.1.0",
    val skin: Int = 0,
    val themeMode: Int = 0,
    val zhLayout: Int = 0,
    val heightPreset: Int = KeyHeightPreset.NORMAL,
    val runMode: Int = 0,
    val haptics: Boolean = true,
    val sound: Boolean = false,
    val halfPunct: Boolean = false,
    val pinyinSymbols: Boolean = true,
    val ruby: Boolean = false,
    val learning: Boolean = true,
    val nextWord: Boolean = true,
    val doubleSpacePeriod: Boolean = true,
    val undoCommit: Boolean = false,
    val inlineComposing: Boolean = true,
    val traditionalOutput: Boolean = false,
    val fuzzyInitials: Boolean = false,
    val fuzzyFinals: Boolean = false,
    val favorites: List<String> = emptyList(),
    val customPhrases: List<CustomPhrase> = emptyList(),
)

object AndroidSettingsBackup {
    const val SCHEMA_V1 = "cnime-android-backup-v1"
    const val MAX_BACKUP_BYTES = 512 * 1024
    const val MAX_SKIN_INDEX = 4
    private const val MAX_FAVORITES = 36

    fun encode(data: AndroidBackupData): String {
        val root = linkedMapOf<String, Any?>(
            "schema" to SCHEMA_V1,
            "appVersion" to data.appVersion,
            "skin" to data.skin.coerceIn(0, MAX_SKIN_INDEX),
            "themeMode" to data.themeMode.coerceIn(0, 2),
            "zhLayout" to data.zhLayout.coerceIn(0, 1),
            "heightPreset" to data.heightPreset.coerceIn(0, KeyHeightPreset.NAMES.size - 1),
            "runMode" to data.runMode.coerceIn(0, 3),
            "haptics" to data.haptics,
            "sound" to data.sound,
            "halfPunct" to data.halfPunct,
            "pinyinSymbols" to data.pinyinSymbols,
            "ruby" to data.ruby,
            "learning" to data.learning,
            "nextWord" to data.nextWord,
            "doubleSpacePeriod" to data.doubleSpacePeriod,
            "undoCommit" to data.undoCommit,
            "inlineComposing" to data.inlineComposing,
            "traditionalOutput" to data.traditionalOutput,
            "fuzzyInitials" to data.fuzzyInitials,
            "fuzzyFinals" to data.fuzzyFinals,
            "favorites" to data.favorites
                .filter { it.isNotEmpty() && '\n' !in it }
                .distinct()
                .take(MAX_FAVORITES),
            "customPhrases" to data.customPhrases.take(CustomPhraseStore.MAX_ENTRIES).map { p ->
                linkedMapOf<String, Any?>(
                    "abbr" to p.abbr,
                    "text" to p.text,
                    "rank" to p.rank.coerceIn(1, CustomPhraseStore.MAX_RANK),
                )
            },
        )
        return MiniJson.encode(root, pretty = true) + "\n"
    }

    fun decode(
        json: String,
        defaults: AndroidBackupData = AndroidBackupData(),
    ): Result<AndroidBackupData> = runCatching {
        require(json.toByteArray(Charsets.UTF_8).size <= MAX_BACKUP_BYTES) {
            "配置文件过大（超过 512 KB）"
        }
        val root = MiniJson.parse(json) as? Map<*, *>
            ?: error("无效的 JSON 配置根节点")
        val schema = root["schema"] as? String
            ?: error("缺少 schema 字段，不是码农输入法配置文件")
        require(schema == SCHEMA_V1) { "不支持的配置版本：$schema" }

        fun intOf(key: String, fallback: Int, range: IntRange): Int =
            ((root[key] as? Number)?.toInt() ?: fallback).coerceIn(range)

        fun boolOf(key: String, fallback: Boolean): Boolean =
            (root[key] as? Boolean) ?: fallback

        val favs = (root["favorites"] as? List<*>)
            ?.mapNotNull { (it as? String)?.takeIf { s -> s.isNotEmpty() && '\n' !in s } }
            ?.distinct()
            ?.take(MAX_FAVORITES)
            ?: defaults.favorites

        val phrasesRaw = root["customPhrases"] as? List<*>
        val phrases = if (phrasesRaw != null) {
            var acc = emptyList<CustomPhrase>()
            for (item in phrasesRaw) {
                val m = item as? Map<*, *> ?: continue
                val abbr = m["abbr"] as? String ?: continue
                val text = m["text"] as? String ?: continue
                val rank = (m["rank"] as? Number)?.toInt() ?: 1
                acc = CustomPhraseStore.upsert(acc, abbr, text, rank)
            }
            acc
        } else {
            defaults.customPhrases
        }

        AndroidBackupData(
            schema = schema,
            appVersion = (root["appVersion"] as? String)?.take(32) ?: defaults.appVersion,
            skin = intOf("skin", defaults.skin, 0..MAX_SKIN_INDEX),
            themeMode = intOf("themeMode", defaults.themeMode, 0..2),
            zhLayout = intOf("zhLayout", defaults.zhLayout, 0..1),
            heightPreset = intOf("heightPreset", defaults.heightPreset, 0 until KeyHeightPreset.NAMES.size),
            runMode = intOf("runMode", defaults.runMode, 0..3),
            haptics = boolOf("haptics", defaults.haptics),
            sound = boolOf("sound", defaults.sound),
            halfPunct = boolOf("halfPunct", defaults.halfPunct),
            pinyinSymbols = boolOf("pinyinSymbols", defaults.pinyinSymbols),
            ruby = boolOf("ruby", defaults.ruby),
            learning = boolOf("learning", defaults.learning),
            nextWord = boolOf("nextWord", defaults.nextWord),
            doubleSpacePeriod = boolOf("doubleSpacePeriod", defaults.doubleSpacePeriod),
            undoCommit = boolOf("undoCommit", defaults.undoCommit),
            inlineComposing = boolOf("inlineComposing", defaults.inlineComposing),
            traditionalOutput = boolOf("traditionalOutput", defaults.traditionalOutput),
            fuzzyInitials = boolOf("fuzzyInitials", defaults.fuzzyInitials),
            fuzzyFinals = boolOf("fuzzyFinals", defaults.fuzzyFinals),
            favorites = favs,
            customPhrases = phrases,
        )
    }
}

/**
 * Minimal, strict RFC-8259 JSON encoder and recursive-descent parser (no Android/JVM deps).
 */
internal object MiniJson {
    private const val MAX_DEPTH = 16

    fun encode(value: Any?, pretty: Boolean = false): String {
        val sb = StringBuilder()
        writeValue(sb, value, pretty, 0)
        return sb.toString()
    }

    fun parse(input: String): Any? {
        val parser = Parser(input)
        val value = parser.parseValue(0)
        parser.skipWhitespace()
        if (!parser.isAtEnd()) error("Unexpected trailing JSON content at index ${parser.pos}")
        return value
    }

    private fun writeValue(sb: StringBuilder, value: Any?, pretty: Boolean, depth: Int) {
        when (value) {
            null -> sb.append("null")
            is Boolean -> sb.append(if (value) "true" else "false")
            is Number -> sb.append(value.toString())
            is String -> writeString(sb, value)
            is Map<*, *> -> {
                if (value.isEmpty()) {
                    sb.append("{}")
                    return
                }
                sb.append('{')
                var first = true
                for ((k, v) in value) {
                    if (!first) sb.append(',')
                    first = false
                    if (pretty) {
                        sb.append('\n')
                        indent(sb, depth + 1)
                    }
                    writeString(sb, k.toString())
                    sb.append(if (pretty) ": " else ":")
                    writeValue(sb, v, pretty, depth + 1)
                }
                if (pretty) {
                    sb.append('\n')
                    indent(sb, depth)
                }
                sb.append('}')
            }
            is List<*> -> {
                if (value.isEmpty()) {
                    sb.append("[]")
                    return
                }
                sb.append('[')
                for ((idx, item) in value.withIndex()) {
                    if (idx > 0) sb.append(',')
                    if (pretty) {
                        sb.append('\n')
                        indent(sb, depth + 1)
                    }
                    writeValue(sb, item, pretty, depth + 1)
                }
                if (pretty) {
                    sb.append('\n')
                    indent(sb, depth)
                }
                sb.append(']')
            }
            else -> writeString(sb, value.toString())
        }
    }

    private fun indent(sb: StringBuilder, depth: Int) {
        repeat(depth * 2) { sb.append(' ') }
    }

    private fun writeString(sb: StringBuilder, s: String) {
        sb.append('"')
        for (ch in s) {
            when (ch) {
                '"' -> sb.append("\\\"")
                '\\' -> sb.append("\\\\")
                '\b' -> sb.append("\\b")
                '\u000C' -> sb.append("\\f")
                '\n' -> sb.append("\\n")
                '\r' -> sb.append("\\r")
                '\t' -> sb.append("\\t")
                else -> if (ch.code < 0x20) {
                    sb.append("\\u%04x".format(ch.code))
                } else {
                    sb.append(ch)
                }
            }
        }
        sb.append('"')
    }

    private class Parser(private val s: String) {
        var pos = 0

        fun isAtEnd(): Boolean = pos >= s.length

        fun skipWhitespace() {
            while (pos < s.length && (s[pos] == ' ' || s[pos] == '\n' || s[pos] == '\r' || s[pos] == '\t')) {
                pos++
            }
        }

        fun parseValue(depth: Int): Any? {
            if (depth > MAX_DEPTH) error("JSON nesting too deep")
            skipWhitespace()
            if (isAtEnd()) error("Unexpected end of JSON")
            return when (s[pos]) {
                '{' -> parseObject(depth + 1)
                '[' -> parseArray(depth + 1)
                '"' -> parseString()
                't' -> expectLiteral("true", true)
                'f' -> expectLiteral("false", false)
                'n' -> expectLiteral("null", null)
                '-', in '0'..'9' -> parseNumber()
                else -> error("Unexpected character '${s[pos]}' at index $pos")
            }
        }

        private fun parseObject(depth: Int): Map<String, Any?> {
            pos++ // '{'
            skipWhitespace()
            val map = LinkedHashMap<String, Any?>()
            if (!isAtEnd() && s[pos] == '}') {
                pos++
                return map
            }
            while (true) {
                skipWhitespace()
                if (isAtEnd() || s[pos] != '"') error("Expected string key at index $pos")
                val key = parseString()
                skipWhitespace()
                if (isAtEnd() || s[pos] != ':') error("Expected ':' at index $pos")
                pos++
                val value = parseValue(depth)
                map[key] = value
                skipWhitespace()
                if (isAtEnd()) error("Unterminated JSON object")
                when (s[pos]) {
                    ',' -> pos++
                    '}' -> {
                        pos++
                        return map
                    }
                    else -> error("Expected ',' or '}' at index $pos")
                }
            }
        }

        private fun parseArray(depth: Int): List<Any?> {
            pos++ // '['
            skipWhitespace()
            val list = ArrayList<Any?>()
            if (!isAtEnd() && s[pos] == ']') {
                pos++
                return list
            }
            while (true) {
                list.add(parseValue(depth))
                skipWhitespace()
                if (isAtEnd()) error("Unterminated JSON array")
                when (s[pos]) {
                    ',' -> pos++
                    ']' -> {
                        pos++
                        return list
                    }
                    else -> error("Expected ',' or ']' at index $pos")
                }
            }
        }

        private fun parseString(): String {
            pos++ // opening '"'
            val sb = StringBuilder()
            while (pos < s.length) {
                val ch = s[pos++]
                when (ch) {
                    '"' -> return sb.toString()
                    '\\' -> {
                        if (pos >= s.length) error("Unterminated escape")
                        when (val esc = s[pos++]) {
                            '"' -> sb.append('"')
                            '\\' -> sb.append('\\')
                            '/' -> sb.append('/')
                            'b' -> sb.append('\b')
                            'f' -> sb.append('\u000C')
                            'n' -> sb.append('\n')
                            'r' -> sb.append('\r')
                            't' -> sb.append('\t')
                            'u' -> {
                                if (pos + 4 > s.length) error("Incomplete \\u escape")
                                val hex = s.substring(pos, pos + 4)
                                val code = hex.toIntOrNull(16) ?: error("Invalid \\u escape: $hex")
                                sb.append(code.toChar())
                                pos += 4
                            }
                            else -> error("Unknown escape \\$esc")
                        }
                    }
                    else -> {
                        if (ch.code < 0x20) error("Unescaped control char in JSON string")
                        sb.append(ch)
                    }
                }
            }
            error("Unterminated JSON string")
        }

        private fun parseNumber(): Number {
            val start = pos
            if (s[pos] == '-') pos++
            if (isAtEnd() || s[pos] !in '0'..'9') error("Invalid number at index $start")
            if (s[pos] == '0') {
                pos++
            } else {
                while (pos < s.length && s[pos] in '0'..'9') pos++
            }
            var isFloat = false
            if (pos < s.length && s[pos] == '.') {
                isFloat = true
                pos++
                if (isAtEnd() || s[pos] !in '0'..'9') error("Invalid fraction at index $pos")
                while (pos < s.length && s[pos] in '0'..'9') pos++
            }
            if (pos < s.length && (s[pos] == 'e' || s[pos] == 'E')) {
                isFloat = true
                pos++
                if (pos < s.length && (s[pos] == '+' || s[pos] == '-')) pos++
                if (isAtEnd() || s[pos] !in '0'..'9') error("Invalid exponent at index $pos")
                while (pos < s.length && s[pos] in '0'..'9') pos++
            }
            val token = s.substring(start, pos)
            return if (isFloat) {
                token.toDoubleOrNull() ?: error("Invalid float: $token")
            } else {
                token.toLongOrNull() ?: token.toDoubleOrNull() ?: error("Invalid int: $token")
            }
        }

        private fun <T> expectLiteral(lit: String, result: T): T {
            if (!s.regionMatches(pos, lit, 0, lit.length)) error("Expected '$lit' at index $pos")
            pos += lit.length
            return result
        }
    }
}
