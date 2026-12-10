package link.socie.ime

import android.content.Context
import android.graphics.Paint
import java.util.concurrent.ConcurrentHashMap
import link.socie.ime.ui.EmojiFont

/**
 * Emoji from `assets/emoji/emoji.txt` (built from Unicode's emoji-test.txt by
 * tools/gen_symbol_assets.py), keeping only those the phone's font can draw; and CLDR's Chinese
 * keywords and names (`keywords.txt`, `names.txt`) for offering emoji by word and naming symbols.
 *
 * Each table loads once, under its own lock, so a keystroke looking up a keyword never waits for
 * the emoji list being checked glyph by glyph on the loader thread.
 */
object EmojiData {
    class Item(val emoji: String, val tones: List<String>)
    class Group(val name: String, val icon: String, val items: List<Item>)

    private val ICONS = mapOf(
        "笑脸与表情" to "😀", "人物与手势" to "👋", "动物与自然" to "🐻", "食物与饮料" to "🍔", "活动" to "⚽",
        "旅行与地点" to "🚗", "物品" to "💡", "符号" to "❤️", "旗帜" to "🏳️",
    )

    @Volatile private var groups: List<Group>? = null
    @Volatile private var drawableReady = false
    private val emojiLock = Any()
    private val items = ConcurrentHashMap<String, Item>()
    private val baseOfVariant = ConcurrentHashMap<String, String>()

    @Volatile private var keywords: Map<String, List<String>>? = null
    private val keywordsLock = Any()
    @Volatile private var names: Map<String, String>? = null
    private val namesLock = Any()

    private val paint by lazy { Paint().apply { typeface = EmojiFont.typeface } }

    fun groups(context: Context): List<Group> {
        groups?.let { return it }
        synchronized(emojiLock) {
            groups?.let { return it }
            return runCatching { load(context) }
                .onSuccess { loaded ->
                    groups = loaded
                    drawableReady = true
                }
                .getOrDefault(emptyList())
        }
    }

    /** Ensures drawable emoji items (`itemOf`, `baseOf`) are indexed without building panel groups. */
    fun ensureDrawableIndex(context: Context) {
        if (drawableReady) return
        synchronized(emojiLock) {
            if (drawableReady) return
            runCatching {
                context.assets.open("emoji/emoji.txt").bufferedReader(Charsets.UTF_8).useLines { lines ->
                    lines.forEach { line ->
                        if (line.isNotEmpty() && !line.startsWith("@")) {
                            indexEmojiLine(line)
                        }
                    }
                }
            }.onSuccess {
                drawableReady = true
            }
        }
    }

    private fun indexEmojiLine(line: String): Item? {
        val parts = line.split('\t')
        val emoji = parts[0]
        items[emoji]?.let { return it }
        if (!canDraw(emoji)) return null
        val tones = if (parts.size > 1) parts[1].split(' ').filter { it.isNotEmpty() && canDraw(it) } else emptyList()
        val kept = if (tones.size == 5) tones else emptyList()
        val item = Item(emoji, kept)
        for (t in kept) baseOfVariant[t] = emoji
        items[emoji] = item
        return item
    }

    /** The plain (yellow) emoji a skin-tone variant belongs to, if [text] is one. */
    fun baseOf(text: String): String? = baseOfVariant[text]

    /** The emoji (plain form) with its tone variants, if [text] is a drawable emoji or one of its variants. */
    fun itemOf(text: String): Item? = items[baseOfVariant[text] ?: text]

    fun canDraw(text: String): Boolean = synchronized(paint) { paint.hasGlyph(text) }

    private fun load(context: Context): List<Group> {
        val out = ArrayList<Group>()
        var name: String? = null
        var groupItems = ArrayList<Item>()
        context.assets.open("emoji/emoji.txt").bufferedReader(Charsets.UTF_8).useLines { lines ->
            lines.forEach { line ->
                if (line.startsWith("@")) {
                    name?.let { out += Group(it, ICONS[it] ?: it, groupItems) }
                    name = line.substring(1)
                    groupItems = ArrayList()
                } else if (line.isNotEmpty()) {
                    indexEmojiLine(line)?.let { groupItems += it }
                }
            }
        }
        name?.let { out += Group(it, ICONS[it] ?: it, groupItems) }
        return out.filter { it.items.isNotEmpty() }
    }

    /**
     * Emoji CLDR files under the Chinese word [word] (笑脸 → 😀 😃 😁), drawable ones only. CLDR's
     * symbols are left out: its keywords for them are loose (中国 → ¥).
     */
    fun emojiForWord(context: Context, word: String): List<String> {
        ensureDrawableIndex(context)
        return keywordTable(context)[word].orEmpty().filter { itemOf(it) != null }
    }

    /** Emoji under every CLDR keyword that starts with [prefix] but is longer (笑 → 笑脸, 笑哭 …). */
    fun emojiForPrefix(context: Context, prefix: String): List<String> {
        if (prefix.isEmpty()) return emptyList()
        ensureDrawableIndex(context)
        val out = LinkedHashSet<String>()
        for ((word, list) in keywordTable(context)) {
            if (word.length > prefix.length && word.startsWith(prefix)) list.filterTo(out) { itemOf(it) != null }
        }
        return out.toList()
    }

    /** CLDR's Chinese name of an emoji or symbol (→ 向右的箭头), if it has one. */
    fun nameOf(context: Context, text: String): String? = nameTable(context)[text]

    private fun keywordTable(context: Context): Map<String, List<String>> {
        keywords?.let { return it }
        synchronized(keywordsLock) {
            keywords?.let { return it }
            val map = HashMap<String, List<String>>(4096)
            runCatching {
                context.assets.open("emoji/keywords.txt").bufferedReader(Charsets.UTF_8).useLines { lines ->
                    lines.forEach { line ->
                        val tab = line.indexOf('\t')
                        if (tab > 0) map[line.substring(0, tab)] = line.substring(tab + 1).split(' ').filter { it.isNotEmpty() }
                    }
                }
            }.onSuccess {
                keywords = map
            }
            return map
        }
    }

    private fun nameTable(context: Context): Map<String, String> {
        names?.let { return it }
        synchronized(namesLock) {
            names?.let { return it }
            val map = HashMap<String, String>(2048)
            runCatching {
                context.assets.open("emoji/names.txt").bufferedReader(Charsets.UTF_8).useLines { lines ->
                    lines.forEach { line ->
                        val tab = line.indexOf('\t')
                        if (tab > 0) map[line.substring(0, tab)] = line.substring(tab + 1)
                    }
                }
            }.onSuccess {
                names = map
            }
            return map
        }
    }

    /** Loads only what typing suggestions need; panel groups and symbol names load on demand. */
    fun preloadForTyping(context: Context) {
        keywordTable(context)
        ensureDrawableIndex(context)
    }

    /** Loads everything ahead of first use; safe from any thread. Keywords first: typing needs them. */
    fun preload(context: Context) {
        preloadForTyping(context)
        groups(context)
        nameTable(context)
    }
}
