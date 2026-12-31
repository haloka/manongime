package link.socie.ime

import android.content.Context
import android.content.SharedPreferences
import link.socie.ime.ui.Skins
import link.socie.ime.ui.SymbolFamily

/** Keyboard preferences, kept in the default credential-encrypted storage like everything else. */
object ImePrefs {
    const val THEME_FOLLOW_SYSTEM = 0
    const val THEME_LIGHT = 1
    const val THEME_DARK = 2

    private const val FILE = "cnime_prefs"
    const val KEY_SKIN = "skin"
    const val KEY_THEME = "theme"
    private const val KEY_HAPTICS = "haptics"
    const val KEY_HALF_PUNCT = "half_punct"
    const val KEY_PINYIN_SYMBOLS = "pinyin_symbols"
    const val KEY_RUBY = "ruby"
    private const val KEY_FAVORITES = "favorite_symbols"
    private const val KEY_EMOJI_TONES = "emoji_tones"
    private const val KEY_FAMILY = "symbol_family"
    const val KEY_LEARNING = "personal_learning"
    const val KEY_NEXT_WORD = "next_word_prediction"
    const val KEY_CLEAR_LEARNING_SEQ = "clear_learning_seq"
    const val KEY_RUN_MODE = "run_mode"
    const val KEY_CLIPBOARD_SYNC = "clipboard_sync"
    const val KEY_P2P_RELOAD_SEQ = "p2p_reload_seq"
    const val KEY_USER_DATA_RELOAD_SEQ = "user_data_reload_seq"
    const val KEY_ZH_LAYOUT = "zh_layout"
    const val KEY_HEIGHT_PRESET = "key_height_preset"
    private const val KEY_SOUND = "key_sound"
    private const val KEY_DOUBLE_SPACE_PERIOD = "double_space_period"
    const val KEY_UNDO_COMMIT_V2 = "undo_commit_v2"
    const val KEY_INLINE_COMPOSING = "inline_composing"
    const val KEY_TRADITIONAL = "traditional_output"
    const val KEY_FUZZY_INITIALS = "fuzzy_initials"
    const val KEY_FUZZY_FINALS = "fuzzy_finals"
    const val KEY_CUSTOM_PHRASES = "custom_phrases_json"

    const val ZH_LAYOUT_QWERTY = 0
    const val ZH_LAYOUT_T9 = 1

    const val RUN_MODE_AUTO = 0
    const val RUN_MODE_SMART = 1
    const val RUN_MODE_LOCAL = 2
    const val RUN_MODE_GEEK = 3

    private val RECENT_LIMIT = mapOf(SymbolFamily.EMOJI to 32, SymbolFamily.KAOMOJI to 12, SymbolFamily.SYMBOL to 18)
    private const val FAVORITE_LIMIT = 36

    fun skin(context: Context): Int = prefs(context).getInt(KEY_SKIN, Skins.COSMIC).coerceIn(0, Skins.NAMES.size - 1)

    fun setSkin(context: Context, skin: Int) = prefs(context).edit().putInt(KEY_SKIN, skin).apply()

    fun themeMode(context: Context): Int = prefs(context).getInt(KEY_THEME, THEME_FOLLOW_SYSTEM)

    fun setThemeMode(context: Context, mode: Int) = prefs(context).edit().putInt(KEY_THEME, mode).apply()

    fun haptics(context: Context): Boolean = prefs(context).getBoolean(KEY_HAPTICS, true)

    fun setHaptics(context: Context, on: Boolean) = prefs(context).edit().putBoolean(KEY_HAPTICS, on).apply()

    fun sound(context: Context): Boolean = prefs(context).getBoolean(KEY_SOUND, false)

    fun setSound(context: Context, on: Boolean) = prefs(context).edit().putBoolean(KEY_SOUND, on).apply()

    fun heightPreset(context: Context): Int =
        prefs(context).getInt(KEY_HEIGHT_PRESET, KeyHeightPreset.NORMAL).coerceIn(0, KeyHeightPreset.NAMES.size - 1)

    fun setHeightPreset(context: Context, preset: Int) =
        prefs(context).edit().putInt(KEY_HEIGHT_PRESET, preset.coerceIn(0, KeyHeightPreset.NAMES.size - 1)).apply()

    fun doubleSpacePeriod(context: Context): Boolean = prefs(context).getBoolean(KEY_DOUBLE_SPACE_PERIOD, true)

    fun setDoubleSpacePeriod(context: Context, on: Boolean) =
        prefs(context).edit().putBoolean(KEY_DOUBLE_SPACE_PERIOD, on).apply()

    /** Opt-in (default OFF): short-window single Backspace tap restores committed pinyin. */
    fun backspaceRestoresPinyin(context: Context): Boolean = prefs(context).getBoolean(KEY_UNDO_COMMIT_V2, false)

    fun setBackspaceRestoresPinyin(context: Context, on: Boolean) =
        prefs(context).edit().putBoolean(KEY_UNDO_COMMIT_V2, on).apply()

    fun undoCommit(context: Context): Boolean = backspaceRestoresPinyin(context)

    fun setUndoCommit(context: Context, on: Boolean) = setBackspaceRestoresPinyin(context, on)

    /** Inline pinyin preview (`InputConnection.setComposingText`) directly inside the editor. */
    fun inlineComposing(context: Context): Boolean = prefs(context).getBoolean(KEY_INLINE_COMPOSING, true)

    fun setInlineComposing(context: Context, on: Boolean) =
        prefs(context).edit().putBoolean(KEY_INLINE_COMPOSING, on).apply()

    /** Presentation-only OpenCC S2T Traditional Chinese output (learning stays Simplified). */
    fun traditionalOutput(context: Context): Boolean = prefs(context).getBoolean(KEY_TRADITIONAL, false)

    fun setTraditionalOutput(context: Context, on: Boolean) =
        prefs(context).edit().putBoolean(KEY_TRADITIONAL, on).apply()

    /** Fuzzy pinyin initials (z/zh, c/ch, s/sh, n/l, f/h, r/l). */
    fun fuzzyInitials(context: Context): Boolean = prefs(context).getBoolean(KEY_FUZZY_INITIALS, false)

    fun setFuzzyInitials(context: Context, on: Boolean) =
        prefs(context).edit().putBoolean(KEY_FUZZY_INITIALS, on).apply()

    /** Fuzzy pinyin finals (an/ang, en/eng, in/ing, ian/iang, uan/uang). */
    fun fuzzyFinals(context: Context): Boolean = prefs(context).getBoolean(KEY_FUZZY_FINALS, false)

    fun setFuzzyFinals(context: Context, on: Boolean) =
        prefs(context).edit().putBoolean(KEY_FUZZY_FINALS, on).apply()

    /** Local custom abbreviation -> phrase table (disabled in password fields, never synced to PC rerank). */
    fun customPhrases(context: Context): List<CustomPhrase> =
        CustomPhraseStore.decodeJson(prefs(context).getString(KEY_CUSTOM_PHRASES, null))

    fun setCustomPhrases(context: Context, phrases: List<CustomPhrase>) =
        prefs(context).edit().putString(KEY_CUSTOM_PHRASES, CustomPhraseStore.encodeJson(phrases)).apply()

    fun exportBackupJson(context: Context, appVersion: String): String =
        AndroidSettingsBackup.encode(
            AndroidBackupData(
                appVersion = appVersion,
                skin = skin(context),
                themeMode = themeMode(context),
                zhLayout = zhLayout(context),
                heightPreset = heightPreset(context),
                runMode = runModePref(context),
                haptics = haptics(context),
                sound = sound(context),
                halfPunct = halfPunct(context),
                pinyinSymbols = pinyinSymbols(context),
                ruby = ruby(context),
                learning = learning(context),
                nextWord = nextWord(context),
                doubleSpacePeriod = doubleSpacePeriod(context),
                undoCommit = backspaceRestoresPinyin(context),
                inlineComposing = inlineComposing(context),
                traditionalOutput = traditionalOutput(context),
                fuzzyInitials = fuzzyInitials(context),
                fuzzyFinals = fuzzyFinals(context),
                favorites = favorites(context),
                customPhrases = customPhrases(context),
            ),
        )

    fun importBackupJson(context: Context, json: String): Result<AndroidBackupData> {
        val current = AndroidBackupData(
            skin = skin(context),
            themeMode = themeMode(context),
            zhLayout = zhLayout(context),
            heightPreset = heightPreset(context),
            runMode = runModePref(context),
            haptics = haptics(context),
            sound = sound(context),
            halfPunct = halfPunct(context),
            pinyinSymbols = pinyinSymbols(context),
            ruby = ruby(context),
            learning = learning(context),
            nextWord = nextWord(context),
            doubleSpacePeriod = doubleSpacePeriod(context),
            undoCommit = backspaceRestoresPinyin(context),
            inlineComposing = inlineComposing(context),
            traditionalOutput = traditionalOutput(context),
            fuzzyInitials = fuzzyInitials(context),
            fuzzyFinals = fuzzyFinals(context),
            favorites = favorites(context),
            customPhrases = customPhrases(context),
        )
        return AndroidSettingsBackup.decode(json, current).onSuccess { data ->
            prefs(context).edit()
                .putInt(KEY_SKIN, data.skin.coerceIn(0, Skins.NAMES.size - 1))
                .putInt(KEY_THEME, data.themeMode)
                .putInt(KEY_ZH_LAYOUT, data.zhLayout)
                .putInt(KEY_HEIGHT_PRESET, data.heightPreset)
                .putInt(KEY_RUN_MODE, data.runMode)
                .putBoolean(KEY_HAPTICS, data.haptics)
                .putBoolean(KEY_SOUND, data.sound)
                .putBoolean(KEY_HALF_PUNCT, data.halfPunct)
                .putBoolean(KEY_PINYIN_SYMBOLS, data.pinyinSymbols)
                .putBoolean(KEY_RUBY, data.ruby)
                .putBoolean(KEY_LEARNING, data.learning)
                .putBoolean(KEY_NEXT_WORD, data.nextWord)
                .putBoolean(KEY_DOUBLE_SPACE_PERIOD, data.doubleSpacePeriod)
                .putBoolean(KEY_UNDO_COMMIT_V2, data.undoCommit)
                .putBoolean(KEY_INLINE_COMPOSING, data.inlineComposing)
                .putBoolean(KEY_TRADITIONAL, data.traditionalOutput)
                .putBoolean(KEY_FUZZY_INITIALS, data.fuzzyInitials)
                .putBoolean(KEY_FUZZY_FINALS, data.fuzzyFinals)
                .putString(KEY_FAVORITES, data.favorites.joinToString("\n"))
                .putString(KEY_CUSTOM_PHRASES, CustomPhraseStore.encodeJson(data.customPhrases))
                .apply()
        }
    }

    /** The toolbar's 「,.」 switch: Chinese types half-width punctuation. */
    fun halfPunct(context: Context): Boolean = prefs(context).getBoolean(KEY_HALF_PUNCT, false)

    fun setHalfPunct(context: Context, on: Boolean) = prefs(context).edit().putBoolean(KEY_HALF_PUNCT, on).apply()

    /** xiaolian also offers 😊 ^_^ among the candidates. */
    fun pinyinSymbols(context: Context): Boolean = prefs(context).getBoolean(KEY_PINYIN_SYMBOLS, true)

    fun setPinyinSymbols(context: Context, on: Boolean) = prefs(context).edit().putBoolean(KEY_PINYIN_SYMBOLS, on).apply()

    /** Tone-marked pinyin under the expanded candidates. */
    fun ruby(context: Context): Boolean = prefs(context).getBoolean(KEY_RUBY, false)

    fun setRuby(context: Context, on: Boolean) = prefs(context).edit().putBoolean(KEY_RUBY, on).apply()

    fun recent(context: Context, family: SymbolFamily): List<String> = list(context, recentKey(family))

    /** Moves [text] to the front of [family]'s recently used list. */
    fun pushRecent(context: Context, family: SymbolFamily, text: String) {
        if (text.isEmpty() || '\n' in text) return
        val items = listOf(text) + recent(context, family).filter { it != text }
        putList(context, recentKey(family), items.take(RECENT_LIMIT.getValue(family)))
    }

    private fun recentKey(family: SymbolFamily) = "recent_" + family.name.lowercase()

    fun favorites(context: Context): List<String> = list(context, KEY_FAVORITES)

    /** Adds or removes [text] from the favourite symbols; true if it is a favourite now. */
    fun toggleFavorite(context: Context, text: String): Boolean {
        if (text.isEmpty() || '\n' in text) return false
        val items = favorites(context)
        val now = text !in items
        putList(context, KEY_FAVORITES, if (now) (items + text).takeLast(FAVORITE_LIMIT) else items - text)
        return now
    }

    /** The skin tone last picked for each emoji that has them: plain emoji → toned variant. */
    fun emojiTones(context: Context): Map<String, String> =
        list(context, KEY_EMOJI_TONES).mapNotNull { line ->
            val tab = line.indexOf('\t')
            if (tab > 0) line.substring(0, tab) to line.substring(tab + 1) else null
        }.toMap()

    /** Remembers [variant] for [base]; the plain emoji itself (or null) forgets the choice. */
    fun setEmojiTone(context: Context, base: String, variant: String?) {
        val tones = emojiTones(context).toMutableMap()
        if (variant == null || variant == base) tones.remove(base) else tones[base] = variant
        putList(context, KEY_EMOJI_TONES, tones.map { (k, v) -> "$k\t$v" })
    }

    /** The symbol panel opens on the family and section used last. */
    fun symbolFamily(context: Context): SymbolFamily =
        SymbolFamily.entries.getOrElse(prefs(context).getInt(KEY_FAMILY, SymbolFamily.SYMBOL.ordinal)) { SymbolFamily.SYMBOL }

    fun setSymbolFamily(context: Context, family: SymbolFamily) = prefs(context).edit().putInt(KEY_FAMILY, family.ordinal).apply()

    fun symbolSection(context: Context, family: SymbolFamily): Int = prefs(context).getInt("section_" + family.name.lowercase(), 0)

    fun setSymbolSection(context: Context, family: SymbolFamily, section: Int) =
        prefs(context).edit().putInt("section_" + family.name.lowercase(), section).apply()

    /** Personal word-frequency & composed-term learning toggle (Password fields always stay off). */
    fun learning(context: Context): Boolean = prefs(context).getBoolean(KEY_LEARNING, true)

    fun setLearning(context: Context, on: Boolean) = prefs(context).edit().putBoolean(KEY_LEARNING, on).apply()

    /** Next-word prediction after committing a Chinese word (Password fields always stay off). */
    fun nextWord(context: Context): Boolean = prefs(context).getBoolean(KEY_NEXT_WORD, true)

    fun setNextWord(context: Context, on: Boolean) = prefs(context).edit().putBoolean(KEY_NEXT_WORD, on).apply()

    fun clearLearningSeq(context: Context): Long = prefs(context).getLong(KEY_CLEAR_LEARNING_SEQ, 0L)

    fun bumpClearLearningSeq(context: Context) {
        val next = clearLearningSeq(context) + 1L
        prefs(context).edit().putLong(KEY_CLEAR_LEARNING_SEQ, next).apply()
    }

    fun runModePref(context: Context): Int = prefs(context).getInt(KEY_RUN_MODE, RUN_MODE_AUTO)

    fun setRunModePref(context: Context, mode: Int) = prefs(context).edit().putInt(KEY_RUN_MODE, mode).apply()

    /** Opt-in PC <-> Android E2E encrypted clipboard sync (locked default: false). */
    fun clipboardSync(context: Context): Boolean = prefs(context).getBoolean(KEY_CLIPBOARD_SYNC, false)

    fun setClipboardSync(context: Context, on: Boolean) =
        prefs(context).edit().putBoolean(KEY_CLIPBOARD_SYNC, on).apply()

    fun p2pReloadSeq(context: Context): Long = prefs(context).getLong(KEY_P2P_RELOAD_SEQ, 0L)

    fun bumpP2pReloadSeq(context: Context) {
        val next = p2pReloadSeq(context) + 1L
        prefs(context).edit().putLong(KEY_P2P_RELOAD_SEQ, next).apply()
    }

    fun userDataReloadSeq(context: Context): Long = prefs(context).getLong(KEY_USER_DATA_RELOAD_SEQ, 0L)

    fun bumpUserDataReloadSeq(context: Context) {
        val next = userDataReloadSeq(context) + 1L
        prefs(context).edit().putLong(KEY_USER_DATA_RELOAD_SEQ, next).apply()
    }

    fun zhLayout(context: Context): Int = prefs(context).getInt(KEY_ZH_LAYOUT, ZH_LAYOUT_QWERTY).coerceIn(0, 1)

    fun setZhLayout(context: Context, mode: Int) =
        prefs(context).edit().putInt(KEY_ZH_LAYOUT, mode.coerceIn(0, 1)).apply()

    private fun list(context: Context, key: String): List<String> =
        prefs(context).getString(key, null)?.split('\n')?.filter { it.isNotEmpty() }.orEmpty()

    private fun putList(context: Context, key: String, items: List<String>) =
        prefs(context).edit().putString(key, items.joinToString("\n")).apply()

    fun registerListener(context: Context, listener: SharedPreferences.OnSharedPreferenceChangeListener) =
        prefs(context).registerOnSharedPreferenceChangeListener(listener)

    fun unregisterListener(context: Context, listener: SharedPreferences.OnSharedPreferenceChangeListener) =
        prefs(context).unregisterOnSharedPreferenceChangeListener(listener)

    private val activePeerListeners = java.util.concurrent.CopyOnWriteArraySet<() -> Unit>()

    /** Transient in-process telemetry of the currently connected compute PC (never persisted). */
    @Volatile
    var activePeerSnapshot: uniffi.ime_ffi.ActivePeerInfoFfi? = null
        set(value) {
            val changed = field != value
            field = value
            if (changed) {
                for (listener in activePeerListeners) {
                    runCatching { listener() }
                }
            }
        }

    /** Transient in-process P2P failure slug (e.g. `protocol_version_mismatch`, never persisted, zero PII). */
    @Volatile
    var lastPeerFailReason: String = ""
        set(value) {
            val changed = field != value
            field = value
            if (changed) {
                for (listener in activePeerListeners) {
                    runCatching { listener() }
                }
            }
        }

    fun addActivePeerListener(listener: () -> Unit) {
        activePeerListeners.add(listener)
    }

    fun removeActivePeerListener(listener: () -> Unit) {
        activePeerListeners.remove(listener)
    }

    private fun prefs(context: Context): SharedPreferences = context.getSharedPreferences(FILE, Context.MODE_PRIVATE)
}
