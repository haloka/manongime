package link.socie.ime.ui

import uniffi.ime_ffi.T9SidebarKind

enum class KeyKind {
    CHAR, FN, ACCENT, SPACE,
    /** No key face, as for emoji; pressed it gets one. */
    BARE,
    /** A section title inside a scrolling grid: drawn, never pressed. */
    HEADER,
    /** Several choices side by side in one key (表情｜颜文字｜符号); see [KeySpec.segments]. */
    SEGMENTED,
    /** A left-aligned list entry (Unicode blocks); LIST_ON is the selected one. */
    LIST,
    LIST_ON,
}

enum class KeyIcon { BACKSPACE, SHIFT, SHIFT_ON, SHIFT_LOCK, SPACE, ENTER, LEFT, RIGHT, UP, DOWN }

/** Optional semantic colour role used by multi-tone skins (`Skins.PASTEL`). */
enum class KeyTone { DEFAULT, SKY, APRICOT, SAGE, CORAL }

/** Marks the four outer corner keys that use an asymmetric pebble corner radius in `Skins.PASTEL`. */
enum class KeyCorner { NORMAL, TOP_LEFT, TOP_RIGHT, BOTTOM_LEFT, BOTTOM_RIGHT }

enum class EditOp { LEFT, RIGHT, UP, DOWN, HOME, END, SELECT, SELECT_ALL, COPY, CUT, PASTE }

enum class ShiftState { OFF, ON, LOCKED }

/** The three kinds of thing the symbol panel offers, switched along its bottom row. */
enum class SymbolFamily(val label: String) { EMOJI("表情"), KAOMOJI("颜文字"), SYMBOL("符号") }

sealed interface KeyAction {
    /** A letter for composing or, in English, for direct input. Always lower case here. */
    data class Letter(val ch: Char) : KeyAction
    data class T9Digit(val digit: Char) : KeyAction
    data object T9One : KeyAction
    data class T9LockSyllable(val syllable: String, val consumedDigits: Int) : KeyAction
    /** Applies an arbitrary-interval T9 slot constraint `[startDigit, endDigit) = syllable`. */
    data class T9ConstrainSlot(val startDigit: Int, val endDigit: Int, val syllable: String) : KeyAction
    /** Clears any active T9 slot constraint overlapping `[startDigit, endDigit)`. */
    data class T9ClearSlotConstraint(val startDigit: Int, val endDigit: Int) : KeyAction
    /** Restores the collapsed T9 left rail from temporary slot mode back to `slot 0` prefix mode. */
    data object T9ResetRailToSlot0 : KeyAction
    data object ClearComposition : KeyAction
    data class Text(val text: String) : KeyAction
    /** An opening and closing pair, inserted with the cursor left between them. */
    data class Pair(val open: String, val close: String) : KeyAction
    data class Edit(val op: EditOp) : KeyAction
    data object Backspace : KeyAction
    data object Space : KeyAction
    data object Enter : KeyAction
    data object Shift : KeyAction
    data object Separator : KeyAction
    data object ToggleLang : KeyAction
    data object ShowNumbers : KeyAction
    data object ShowSymbols : KeyAction
    data object ShowLetters : KeyAction
    data object MoreSymbols : KeyAction
    /** An emoji, kaomoji or symbol from the symbol panel; remembered as recently used. */
    data class Pick(val family: SymbolFamily, val text: String) : KeyAction
    data class Family(val family: SymbolFamily) : KeyAction
    /** A symbol category chosen from the 全部分类 picker. */
    data class Category(val index: Int) : KeyAction
    data class Block(val index: Int) : KeyAction
    /** 大写 on the 拼音 category. */
    data object ToggleCase : KeyAction
    data class HexDigit(val digit: Char) : KeyAction
    data object HexClear : KeyAction
    data object HexInsert : KeyAction
    data object HexClose : KeyAction
}

/** One choice of a [KeyKind.SEGMENTED] key. */
data class Segment(val label: String, val action: KeyAction)

data class KeySpec(
    val action: KeyAction,
    val label: String? = null,
    val kind: KeyKind = KeyKind.CHAR,
    /** Fixed width in letter-key units; ignored when [fill] is above 0. */
    val units: Float = 1f,
    /** Share of whatever width the fixed keys leave. */
    val fill: Float = 0f,
    /** Small corner character; a long press types it. */
    val hint: String? = null,
    /** Choices offered on a long press; [longPressSelected] starts selected. */
    val longPress: List<String> = emptyList(),
    val longPressSelected: Int = 0,
    val icon: KeyIcon? = null,
    /** Small text before / after the label, as in 中/英. */
    val pre: String? = null,
    val sub: String? = null,
    val caption: String? = null,
    val labelDp: Float = 21f,
    /** Size of [pre] and [sub]. */
    val subDp: Float = 11f,
    val captionDp: Float = 10.5f,
    val mutedLabel: Boolean = false,
    val mono: Boolean = false,
    val segments: List<Segment> = emptyList(),
    val selected: Int = -1,
    /** A long press asks the listener for a menu (收藏, 复制, 码位). */
    val menu: Boolean = false,
    val tone: KeyTone = KeyTone.DEFAULT,
    val corner: KeyCorner = KeyCorner.NORMAL,
    /** Non-solid subtle highlight for an unlocked T9 recommended syllable (distinct from solid LIST_ON). */
    val subtleHighlight: Boolean = false,
    /** Lightweight divider drawn above this list row (e.g. between full T9 syllables and initials). */
    val dividerBefore: Boolean = false,
    /** Vertical row span in a [KeyboardLayout.columnGrid] layout (1..rows.size - rowIdx). */
    val rowSpan: Int = 1,
    /** Direct text committed when flicking upward on this key (e.g. `"1"`..`"9"` on T9 keypad). */
    val flickUp: String? = null,
)

data class RowSpec(val keys: List<KeySpec>, val heightDp: Float = 46f, val gapDp: Float = 6f)

/**
 * Rows from top to bottom. The first [scrollRows] rows scroll vertically in a [viewportHeightDp]
 * tall area above the remaining fixed rows. [side] rows, if any, scroll on their own in a
 * [sideWidthDp] wide column to the left of them (the Unicode block list).
 */
data class KeyboardLayout(
    val rows: List<RowSpec>,
    val scrollRows: Int = 0,
    val viewportHeightDp: Float = 0f,
    val scrollRowGapDp: Float = 8f,
    /** Scrolling row where each top-bar tab's section starts. */
    val sections: List<Int> = emptyList(),
    val side: List<RowSpec> = emptyList(),
    val sideWidthDp: Float = 0f,
    val sideRowGapDp: Float = 2f,
    /** Whether the [MAIN] pane in a scrolling layout actually scrolls (false for fixed T9 keypad). */
    val mainScrollable: Boolean = true,
    /** A new layout with the same key keeps the old one's scroll position. */
    val scrollKey: String? = null,
    /** 5-column aligned grid where [side] owns (Col 0, Row 0..scrollRows-1) and all main keys live in FIXED. */
    val columnGrid: Boolean = false,
    /** Horizontal gap between the [side] rail and Col 1 of the main keypad. */
    val sideMainGapDp: Float = 12f,
    /** Column width weights for Col 1..N when [columnGrid] is true. */
    val mainColumnWeights: List<Float> = emptyList(),
    /** Optional compact (landscape) row-height multiplier override (null uses default 0.75f). */
    val compactRowScale: Float? = null,
)

data class EnterSpec(val label: String?, val icon: KeyIcon?, val accent: Boolean)

/**
 * A symbol category. [columns] overrides the grid's column count (拼音 is 5: the letter and its four
 * tones); with [headColumn] the first of every [columns] cells is that plain letter, shown muted.
 */
data class SymbolCategory(
    val name: String,
    val items: List<String>,
    val mono: Boolean = false,
    val columns: Int = 0,
    val headColumn: Boolean = false,
)

object Layouts {
    /** Corner characters a long press types: digits, then symbols; Chinese gets full-width punctuation. */
    private val H1 = "1234567890".map { it.toString() }
    private val H2 = "@#$%&*-+=".map { it.toString() }
    private val H3_EN = listOf("(", ")", "'", "\"", ":", ";", "?")
    private val H3_ZH = listOf("（", "）", "、", "“”", "：", "；", "？")

    val ZH_COMMA_CHOICES = listOf("，", "。", "？", "！", "、", "：", "；", "…")
    val ZH_PERIOD_CHOICES = listOf("。", "？", "！", "…", "·", "～")
    val EN_COMMA_CHOICES = listOf(",", ".", "?", "!", "'", "\"", ":", ";")
    val EN_PERIOD_CHOICES = listOf(".", "?", "!", "…", "@", "/")
    val T9_EN_PERIOD_CHOICES = listOf(".", "?", "!", "...", "@", "/")

    private val PAIRS = setOf(
        "（）", "《》", "【】", "「」", "『』", "〔〕", "“”", "‘’", "()", "[]", "{}", "<>",
        "〈〉", "［］", "｛｝", "''", "\"\"", "``",
    )

    /** Scrolling area of the symbol panels: what three 46 dp key rows took before. */
    private const val GRID_DP = 154f
    private const val CELL_GAP_DP = 4f

    fun actionForSymbol(symbol: String): KeyAction =
        if (symbol in PAIRS) {
            val split = symbol.offsetByCodePoints(0, 1)
            KeyAction.Pair(symbol.substring(0, split), symbol.substring(split))
        } else {
            KeyAction.Text(symbol)
        }

    private fun letters(
        row: String,
        hints: List<String>?,
        upper: Boolean,
        accents: Map<Char, List<String>> = emptyMap(),
    ): List<KeySpec> =
        row.mapIndexed { i, ch ->
            val hint = hints?.getOrNull(i)
            val extra = accents[ch].orEmpty().map { if (upper) upperOf(it) else it }
            KeySpec(
                action = KeyAction.Letter(ch),
                label = if (upper) ch.uppercaseChar().toString() else ch.toString(),
                hint = hint,
                // The corner character stays first, so a plain long press still types it.
                longPress = if (extra.isEmpty()) emptyList() else listOfNotNull(hint) + extra,
            )
        }

    /** ā → Ā, but ß stays ß rather than becoming SS. */
    private fun upperOf(s: String): String = s.uppercase().takeIf { it.length == s.length } ?: s

    /** 中/英 at one size, the active half in full colour (drawn by the key view), the other muted. */
    private fun langKey(chinese: Boolean) = if (chinese) {
        KeySpec(KeyAction.ToggleLang, "中", KeyKind.FN, units = 1.3f, sub = "/英", labelDp = 16f, subDp = 16f, tone = KeyTone.SAGE)
    } else {
        KeySpec(KeyAction.ToggleLang, "英", KeyKind.FN, units = 1.3f, pre = "中/", labelDp = 16f, subDp = 16f, tone = KeyTone.SAGE)
    }

    private fun fn(
        label: String,
        action: KeyAction,
        units: Float = 1.3f,
        fill: Float = 0f,
        tone: KeyTone = KeyTone.DEFAULT,
        corner: KeyCorner = KeyCorner.NORMAL,
    ) = KeySpec(action = action, label = label, kind = KeyKind.FN, units = units, fill = fill, labelDp = 15f, tone = tone, corner = corner)

    private fun backspace(fill: Float = 1f, corner: KeyCorner = KeyCorner.TOP_RIGHT) =
        KeySpec(action = KeyAction.Backspace, kind = KeyKind.FN, fill = fill, icon = KeyIcon.BACKSPACE, tone = KeyTone.APRICOT, corner = corner)

    private fun enter(spec: EnterSpec, units: Float = 1.3f, fill: Float = 0f, corner: KeyCorner = KeyCorner.BOTTOM_RIGHT) = KeySpec(
        action = KeyAction.Enter,
        label = spec.label,
        icon = spec.icon,
        kind = if (spec.accent) KeyKind.ACCENT else KeyKind.FN,
        units = units,
        fill = fill,
        labelDp = 15f,
        tone = KeyTone.CORAL,
        corner = corner,
    )

    private fun space(label: String?) = KeySpec(
        action = KeyAction.Space, label = label, kind = KeyKind.SPACE, fill = 1f, labelDp = 12f, mutedLabel = true,
    )

    /** [halfPunct]: the 「,.」 toolbar switch is on, so Chinese types half-width punctuation too. */
    fun chinese(enter: EnterSpec, halfPunct: Boolean = false): KeyboardLayout = KeyboardLayout(
        listOf(
            RowSpec(letters("qwertyuiop", H1, upper = false)),
            RowSpec(letters("asdfghjkl", H2, upper = false)),
            RowSpec(
                listOf(fn("分词", KeyAction.Separator, fill = 1f, tone = KeyTone.SKY, corner = KeyCorner.TOP_LEFT)) +
                    letters("zxcvbnm", if (halfPunct) H3_EN else H3_ZH, upper = false) +
                    backspace(),
            ),
            RowSpec(
                listOf(
                    fn("符号", KeyAction.ShowSymbols, tone = KeyTone.APRICOT, corner = KeyCorner.BOTTOM_LEFT),
                    fn("123", KeyAction.ShowNumbers, tone = KeyTone.SAGE),
                    if (halfPunct) {
                        KeySpec(KeyAction.Text(","), ",", labelDp = 26f, longPress = EN_COMMA_CHOICES)
                    } else {
                        KeySpec(KeyAction.Text("，"), "，", labelDp = 26f, longPress = ZH_COMMA_CHOICES)
                    },
                    space("码农拼音"),
                    langKey(chinese = true),
                    if (halfPunct) {
                        KeySpec(KeyAction.Text("."), ".", labelDp = 26f, longPress = EN_PERIOD_CHOICES)
                    } else {
                        KeySpec(KeyAction.Text("。"), "。", labelDp = 26f, longPress = ZH_PERIOD_CHOICES)
                    },
                    enter(enter),
                ),
            ),
        ),
    )

    private val T9_ZH_SIDE_PUNCTS = listOf("？", "！", "、", "：", "；", "…", "～", "（", "）", "“”", "@", "/", ".")
    private val T9_EN_SIDE_PUNCTS = listOf("?", "!", ":", ";", "'", "\"", "/", "-", "_", "@")
    private val T9_NUM_SIDE_SYMS = listOf(
        "+", "-", "*", "/", "=", ":", "_", "%", "@", "#",
        ",", "(", ")", "?", "!", ";", "<", ">", "&", "~",
    )
    private val T9_COL_WEIGHTS = listOf(1f, 1f, 1f, 0.82f)
    private const val T9_ROW_DP = 50f
    private const val T9_SIDE_DP = 54f
    private const val T9_SIDE_GAP_DP = 8f
    private const val T9_COMPACT_SCALE = 0.70f

    private fun t9DigitKey(digit: Char, letters: String) = KeySpec(
        action = KeyAction.T9Digit(digit),
        label = digit.toString(),
        caption = letters,
        fill = 1f,
        labelDp = 20f,
        captionDp = 10.5f,
        longPress = listOf(digit.toString()) + letters.lowercase().map { it.toString() },
        flickUp = digit.toString(),
    )

    /** One reachable option in a T9 slot disambiguation rail (same-interval or cross-boundary). */
    data class T9CollapsedSlotOption(
        val startDigit: Int,
        val endDigit: Int,
        val syllable: String,
        val isCrossBoundary: Boolean = false,
    )

    /**
     * Temporary collapsed-rail state when the user taps a top-bar T9 syllable pill: lists
     * reachable options for `[startDigit, endDigit)` with a compact header and `↩首音` reset button.
     */
    data class T9CollapsedSlotRail(
        val startDigit: Int,
        val endDigit: Int,
        val slotOrdinal: Int,
        val options: List<T9CollapsedSlotOption>,
        val activeSyllable: String? = null,
        val leadSyllable: String? = null,
    )

    /**
     * Chinese 9-key (T9) layout using a unified 5-column aligned grid (`columnGrid = true`):
     * - Left scrolling rail (54 dp, Col 0 Row 0..2):
     *   - Idle: deduplicated punctuation list (`scrollKey = "t9_punct"`, keeping `@ / .` reachable).
     *   - Composing (default `slotRail == null`): stratified `slot 0` pinyin syllables & initials
     *     (`scrollKey = "t9_sidebar"`, preserving single-hand muscle memory).
     *   - Composing (temporary `slotRail != null`): reachable two-tier options for the tapped
     *     top-bar syllable slot with `"第k音"` header and `"↩首音"` reset button.
     * - Main keypad (all 16 keys in `FIXED`): `1..9` with upward flick to direct digits `"1".."9"`,
     *   right column `⌫` / (`。` or `.` idle, `重输` composing) / 2-row spanning `发送/确定`,
     *   and aligned bottom row `[符号 | 123 | 码农九宫 (long-press 0) | 中/英]`.
     */
    fun chineseT9(
        enter: EnterSpec,
        halfPunct: Boolean,
        composing: Boolean,
        sidebar: List<String>,
        sidebarConsumed: List<Int>,
        sidebarKinds: List<T9SidebarKind> = emptyList(),
        slotRail: T9CollapsedSlotRail? = null,
    ): KeyboardLayout {
        val sideRows = if (composing && slotRail != null) {
            val rows = ArrayList<RowSpec>(slotRail.options.size + 3)
            rows += RowSpec(
                listOf(
                    KeySpec(
                        action = KeyAction.Text(""),
                        label = "第${slotRail.slotOrdinal}音",
                        kind = KeyKind.HEADER,
                        fill = 1f,
                        labelDp = 10.5f,
                    ),
                ),
                heightDp = 26f,
                gapDp = 0f,
            )
            if (slotRail.activeSyllable != null) {
                rows += RowSpec(
                    listOf(
                        KeySpec(
                            action = KeyAction.T9ClearSlotConstraint(slotRail.startDigit, slotRail.endDigit),
                            label = "全部",
                            kind = KeyKind.LIST,
                            fill = 1f,
                            labelDp = 11.5f,
                            mutedLabel = true,
                        ),
                    ),
                    heightDp = 30f,
                    gapDp = 0f,
                )
            }
            var seenSame = false
            var crossDividerPlaced = false
            for (opt in slotRail.options) {
                if (!opt.isCrossBoundary) seenSame = true
                val dividerBefore = opt.isCrossBoundary && seenSame && !crossDividerPlaced
                if (dividerBefore) crossDividerPlaced = true
                val isSelected = slotRail.activeSyllable != null &&
                    opt.startDigit == slotRail.startDigit &&
                    opt.endDigit == slotRail.endDigit &&
                    opt.syllable.equals(slotRail.activeSyllable, ignoreCase = true)
                val isLead = slotRail.activeSyllable == null &&
                    !opt.isCrossBoundary &&
                    opt.syllable.equals(slotRail.leadSyllable, ignoreCase = true)
                val action = if (isSelected) {
                    KeyAction.T9ClearSlotConstraint(opt.startDigit, opt.endDigit)
                } else {
                    KeyAction.T9ConstrainSlot(opt.startDigit, opt.endDigit, opt.syllable)
                }
                rows += RowSpec(
                    listOf(
                        KeySpec(
                            action = action,
                            label = opt.syllable,
                            kind = if (isSelected) KeyKind.LIST_ON else KeyKind.LIST,
                            fill = 1f,
                            labelDp = if (opt.isCrossBoundary) 13.5f else 14.5f,
                            mutedLabel = opt.isCrossBoundary && !isSelected,
                            subtleHighlight = isLead,
                            dividerBefore = dividerBefore,
                        ),
                    ),
                    heightDp = 34f,
                    gapDp = 0f,
                )
            }
            rows += RowSpec(
                listOf(
                    KeySpec(
                        action = KeyAction.T9ResetRailToSlot0,
                        label = "↩首音",
                        kind = KeyKind.LIST,
                        fill = 1f,
                        labelDp = 10.5f,
                        mutedLabel = true,
                        dividerBefore = slotRail.options.isNotEmpty(),
                    ),
                ),
                heightDp = 30f,
                gapDp = 0f,
            )
            rows
        } else if (composing) {
            var seenFull = false
            var dividerPlaced = false
            sidebar.mapIndexed { i, syl ->
                val consumed = sidebarConsumed.getOrElse(i) { 0 }
                val kind = sidebarKinds.getOrElse(i) { T9SidebarKind.FULL_SYLLABLE }
                val isFull = kind == T9SidebarKind.FULL_SYLLABLE
                if (isFull) seenFull = true
                val dividerBefore = !isFull && seenFull && !dividerPlaced
                if (dividerBefore) dividerPlaced = true
                RowSpec(
                    listOf(
                        KeySpec(
                            action = KeyAction.T9LockSyllable(syl, consumed),
                            label = syl,
                            kind = KeyKind.LIST,
                            fill = 1f,
                            labelDp = if (isFull) 15f else 13.5f,
                            mutedLabel = !isFull,
                            subtleHighlight = i == 0 && isFull,
                            dividerBefore = dividerBefore,
                        ),
                    ),
                    heightDp = 36f,
                    gapDp = 0f,
                )
            }
        } else {
            val marks = if (halfPunct) T9_EN_SIDE_PUNCTS else T9_ZH_SIDE_PUNCTS
            marks.map { sym ->
                RowSpec(
                    listOf(KeySpec(actionForSymbol(sym), sym, KeyKind.LIST, fill = 1f, labelDp = 16f)),
                    heightDp = 36f,
                    gapDp = 0f,
                )
            }
        }

        val oneKey = KeySpec(
            action = KeyAction.T9One,
            label = if (composing) "分词" else if (halfPunct) "," else "，",
            caption = if (composing) "'" else "1",
            fill = 1f,
            labelDp = if (composing) 15f else 20f,
            captionDp = 10.5f,
            longPress = if (composing) {
                listOf("1", "'")
            } else {
                listOf("1") + (if (halfPunct) EN_COMMA_CHOICES else ZH_COMMA_CHOICES)
            },
            flickUp = "1",
        )
        val rightMidKey = if (composing) {
            KeySpec(KeyAction.ClearComposition, "重输", KeyKind.FN, fill = 1f, labelDp = 15f, tone = KeyTone.SKY)
        } else if (halfPunct) {
            KeySpec(
                KeyAction.Text("."),
                ".",
                KeyKind.FN,
                fill = 1f,
                labelDp = 24f,
                longPress = T9_EN_PERIOD_CHOICES,
                tone = KeyTone.SKY,
            )
        } else {
            KeySpec(
                KeyAction.Text("。"),
                "。",
                KeyKind.FN,
                fill = 1f,
                labelDp = 24f,
                longPress = ZH_PERIOD_CHOICES,
                tone = KeyTone.SKY,
            )
        }
        val row1 = RowSpec(
            listOf(oneKey, t9DigitKey('2', "ABC"), t9DigitKey('3', "DEF"), backspace(fill = 1f, corner = KeyCorner.TOP_RIGHT)),
            heightDp = T9_ROW_DP,
            gapDp = 6f,
        )
        val row2 = RowSpec(
            listOf(t9DigitKey('4', "GHI"), t9DigitKey('5', "JKL"), t9DigitKey('6', "MNO"), rightMidKey),
            heightDp = T9_ROW_DP,
            gapDp = 6f,
        )
        val row3 = RowSpec(
            listOf(
                t9DigitKey('7', "PQRS"),
                t9DigitKey('8', "TUV"),
                t9DigitKey('9', "WXYZ"),
                enter(enter, units = 0f, fill = 1f, corner = KeyCorner.BOTTOM_RIGHT).copy(rowSpan = 2, labelDp = 16f),
            ),
            heightDp = T9_ROW_DP,
            gapDp = 6f,
        )
        val row4 = RowSpec(
            listOf(
                fn("符号", KeyAction.ShowSymbols, units = 0f, fill = 1f, tone = KeyTone.APRICOT, corner = KeyCorner.BOTTOM_LEFT),
                fn("123", KeyAction.ShowNumbers, units = 0f, fill = 0.80f, tone = KeyTone.SAGE),
                space("码农九宫").copy(fill = 1.40f, longPress = listOf("0")),
                langKey(chinese = true).copy(units = 0f, fill = 0.80f, corner = KeyCorner.NORMAL),
            ),
            heightDp = T9_ROW_DP,
            gapDp = 6f,
        )
        return KeyboardLayout(
            rows = listOf(row1, row2, row3, row4),
            scrollRows = 3,
            viewportHeightDp = 0f,
            scrollRowGapDp = 8f,
            side = sideRows,
            sideWidthDp = T9_SIDE_DP,
            sideRowGapDp = 4f,
            mainScrollable = false,
            scrollKey = when {
                composing && slotRail != null -> "t9_slot_rail_${slotRail.startDigit}_${slotRail.endDigit}"
                composing -> "t9_sidebar"
                else -> "t9_punct"
            },
            columnGrid = true,
            sideMainGapDp = T9_SIDE_GAP_DP,
            mainColumnWeights = T9_COL_WEIGHTS,
            compactRowScale = T9_COMPACT_SCALE,
        )
    }

    /**
     * T9-matched big-key number pad (`Panel.NUMBERS` when Chinese T9 mode is active).
     *
     * Shares exact 5-column geometry with [chineseT9] for zero height jump on `123 ↔ 返回`, keeps
     * arithmetic/coder symbols in the scrolling left rail, places safe `Space` at R1 C4 (never a
     * destructive clear-all action), and sets `符号` to [KeyCorner.NORMAL] so pastel corner icon
     * substitution does not hide its label.
     */
    fun t9Numbers(enter: EnterSpec): KeyboardLayout {
        fun digit(d: String) = KeySpec(KeyAction.Text(d), d, kind = KeyKind.CHAR, fill = 1f, labelDp = 24f)
        val sideRows = T9_NUM_SIDE_SYMS.map { sym ->
            RowSpec(
                listOf(KeySpec(actionForSymbol(sym), sym, KeyKind.LIST, fill = 1f, labelDp = 16f)),
                heightDp = 36f,
                gapDp = 0f,
            )
        }
        val row1 = RowSpec(
            listOf(digit("1"), digit("2"), digit("3"), backspace(fill = 1f, corner = KeyCorner.TOP_RIGHT)),
            heightDp = T9_ROW_DP,
            gapDp = 6f,
        )
        val row2 = RowSpec(
            listOf(
                digit("4"),
                digit("5"),
                digit("6"),
                KeySpec(
                    action = KeyAction.Space,
                    label = null,
                    kind = KeyKind.FN,
                    fill = 1f,
                    icon = KeyIcon.SPACE,
                    tone = KeyTone.DEFAULT,
                    corner = KeyCorner.NORMAL,
                ),
            ),
            heightDp = T9_ROW_DP,
            gapDp = 6f,
        )
        val row3 = RowSpec(
            listOf(
                digit("7"),
                digit("8"),
                digit("9"),
                enter(enter, units = 0f, fill = 1f, corner = KeyCorner.BOTTOM_RIGHT).copy(rowSpan = 2, labelDp = 16f),
            ),
            heightDp = T9_ROW_DP,
            gapDp = 6f,
        )
        val row4 = RowSpec(
            listOf(
                fn("返回", KeyAction.ShowLetters, units = 0f, fill = 1f, tone = KeyTone.SAGE, corner = KeyCorner.BOTTOM_LEFT),
                fn("符号", KeyAction.ShowSymbols, units = 0f, fill = 1f, tone = KeyTone.APRICOT, corner = KeyCorner.NORMAL),
                digit("0"),
                KeySpec(
                    action = KeyAction.Text("."),
                    label = ".",
                    kind = KeyKind.CHAR,
                    fill = 1f,
                    labelDp = 24f,
                    longPress = listOf(".", ",", ":", "-", "/"),
                ),
            ),
            heightDp = T9_ROW_DP,
            gapDp = 6f,
        )
        return KeyboardLayout(
            rows = listOf(row1, row2, row3, row4),
            scrollRows = 3,
            viewportHeightDp = 0f,
            scrollRowGapDp = 8f,
            side = sideRows,
            sideWidthDp = T9_SIDE_DP,
            sideRowGapDp = 4f,
            mainScrollable = false,
            scrollKey = "t9_num_syms",
            columnGrid = true,
            sideMainGapDp = T9_SIDE_GAP_DP,
            mainColumnWeights = T9_COL_WEIGHTS,
            compactRowScale = T9_COMPACT_SCALE,
        )
    }

    /** Routes `Panel.NUMBERS` to the big-key T9 pad only when Chinese T9 is active. */
    fun numbersForMode(enter: EnterSpec, t9Active: Boolean): KeyboardLayout =
        if (t9Active) t9Numbers(enter) else numbers(enter)

    /** [accents]: long-press choices per letter (a → ā á ǎ à ä …), after its corner character. */
    fun english(shift: ShiftState, enter: EnterSpec, accents: Map<Char, List<String>> = emptyMap()): KeyboardLayout {
        val upper = shift != ShiftState.OFF
        val shiftIcon = when (shift) {
            ShiftState.OFF -> KeyIcon.SHIFT
            ShiftState.ON -> KeyIcon.SHIFT_ON
            ShiftState.LOCKED -> KeyIcon.SHIFT_LOCK
        }
        return KeyboardLayout(
            listOf(
                RowSpec(letters("qwertyuiop", H1, upper, accents)),
                RowSpec(letters("asdfghjkl", H2, upper, accents)),
                RowSpec(
                    listOf(KeySpec(KeyAction.Shift, kind = KeyKind.FN, fill = 1f, icon = shiftIcon, tone = KeyTone.SKY, corner = KeyCorner.TOP_LEFT)) +
                        letters("zxcvbnm", H3_EN, upper, accents) +
                        backspace(),
                ),
                RowSpec(
                    listOf(
                        fn("符号", KeyAction.ShowSymbols, tone = KeyTone.APRICOT, corner = KeyCorner.BOTTOM_LEFT),
                        fn("123", KeyAction.ShowNumbers, tone = KeyTone.SAGE),
                        KeySpec(KeyAction.Text(","), ",", labelDp = 24f, longPress = EN_COMMA_CHOICES),
                        space("码农 English"),
                        langKey(chinese = false),
                        KeySpec(KeyAction.Text("."), ".", labelDp = 24f, longPress = EN_PERIOD_CHOICES),
                        enter(enter),
                    ),
                ),
            ),
        )
    }

    fun password(shift: ShiftState, enter: EnterSpec): KeyboardLayout {
        val upper = shift != ShiftState.OFF
        val shiftIcon = when (shift) {
            ShiftState.OFF -> KeyIcon.SHIFT
            ShiftState.ON -> KeyIcon.SHIFT_ON
            ShiftState.LOCKED -> KeyIcon.SHIFT_LOCK
        }
        return KeyboardLayout(
            listOf(
                RowSpec(H1.map { KeySpec(KeyAction.Text(it), it, labelDp = 18f) }, 40f),
                RowSpec(letters("qwertyuiop", null, upper)),
                RowSpec(letters("asdfghjkl", H2, upper)),
                RowSpec(
                    listOf(KeySpec(KeyAction.Shift, kind = KeyKind.FN, fill = 1f, icon = shiftIcon, tone = KeyTone.SKY, corner = KeyCorner.TOP_LEFT)) +
                        letters("zxcvbnm", H3_EN, upper) +
                        backspace(),
                ),
                RowSpec(
                    listOf(
                        fn("123", KeyAction.ShowNumbers, tone = KeyTone.SAGE, corner = KeyCorner.BOTTOM_LEFT),
                        KeySpec(KeyAction.Text(","), ",", labelDp = 24f),
                        space("码农 English"),
                        KeySpec(KeyAction.Text("."), ".", labelDp = 24f),
                        enter(enter),
                    ),
                ),
            ),
        )
    }

    fun numbers(enter: EnterSpec): KeyboardLayout {
        fun chars(s: String, dp: Float) = s.map { KeySpec(KeyAction.Text(it.toString()), it.toString(), labelDp = dp) }
        return KeyboardLayout(
            listOf(
                RowSpec(chars("1234567890", 22f)),
                RowSpec(chars("@#$%&-+()/", 22f)),
                RowSpec(
                    listOf(fn("=\\<", KeyAction.MoreSymbols, fill = 1f, tone = KeyTone.SKY, corner = KeyCorner.TOP_LEFT).copy(labelDp = 15f)) +
                        chars("*\"':;!?", 23f) +
                        backspace(),
                ),
                RowSpec(
                    listOf(
                        fn("返回", KeyAction.ShowLetters, tone = KeyTone.SAGE, corner = KeyCorner.BOTTOM_LEFT),
                        fn("符号", KeyAction.ShowSymbols, tone = KeyTone.APRICOT),
                        KeySpec(KeyAction.Text(","), ",", labelDp = 24f),
                        space(null),
                        KeySpec(KeyAction.Text("."), ".", labelDp = 24f),
                        enter(enter),
                    ),
                ),
            ),
        )
    }

    fun numberPad(enter: EnterSpec): KeyboardLayout {
        fun digit(d: String) = KeySpec(KeyAction.Text(d), d, fill = 1f, labelDp = 24f)
        fun side(spec: KeySpec, tone: KeyTone = KeyTone.DEFAULT, corner: KeyCorner = KeyCorner.NORMAL) =
            spec.copy(kind = KeyKind.FN, fill = 0.75f, labelDp = 20f, tone = tone, corner = corner)
        return KeyboardLayout(
            listOf(
                RowSpec(listOf(digit("1"), digit("2"), digit("3"), side(KeySpec(KeyAction.Text("-"), "-"), tone = KeyTone.SKY, corner = KeyCorner.TOP_RIGHT))),
                RowSpec(listOf(digit("4"), digit("5"), digit("6"), side(KeySpec(KeyAction.Space, icon = KeyIcon.SPACE)))),
                RowSpec(listOf(digit("7"), digit("8"), digit("9"), side(KeySpec(KeyAction.Backspace, icon = KeyIcon.BACKSPACE), tone = KeyTone.APRICOT))),
                RowSpec(
                    listOf(
                        KeySpec(KeyAction.Text(","), ",", KeyKind.FN, fill = 1f, labelDp = 22f, tone = KeyTone.SAGE, corner = KeyCorner.BOTTOM_LEFT),
                        digit("0"),
                        KeySpec(KeyAction.Text("."), ".", KeyKind.FN, fill = 1f, labelDp = 22f),
                        enter(enter, fill = 0.75f, corner = KeyCorner.BOTTOM_RIGHT),
                    ),
                ),
            ),
        )
    }

    fun edit(selecting: Boolean, enter: EnterSpec): KeyboardLayout {
        fun op(
            label: String?,
            op: EditOp,
            icon: KeyIcon? = null,
            kind: KeyKind = KeyKind.FN,
            tone: KeyTone = KeyTone.DEFAULT,
            corner: KeyCorner = KeyCorner.NORMAL,
        ) = KeySpec(KeyAction.Edit(op), label, kind, fill = 1f, icon = icon, labelDp = 15f, tone = tone, corner = corner)
        return KeyboardLayout(
            listOf(
                RowSpec(
                    listOf(
                        op("行首", EditOp.HOME, corner = KeyCorner.TOP_LEFT),
                        op(null, EditOp.UP, KeyIcon.UP, kind = KeyKind.CHAR),
                        op("行尾", EditOp.END),
                        op("复制", EditOp.COPY, tone = KeyTone.SKY, corner = KeyCorner.TOP_RIGHT),
                    ),
                ),
                RowSpec(
                    listOf(
                        op(null, EditOp.LEFT, KeyIcon.LEFT, kind = KeyKind.CHAR),
                        op(
                            if (selecting) "选择中" else "选择",
                            EditOp.SELECT,
                            kind = if (selecting) KeyKind.ACCENT else KeyKind.FN,
                            tone = if (selecting) KeyTone.CORAL else KeyTone.SKY,
                        ),
                        op(null, EditOp.RIGHT, KeyIcon.RIGHT, kind = KeyKind.CHAR),
                        op("剪切", EditOp.CUT, tone = KeyTone.SKY),
                    ),
                ),
                RowSpec(
                    listOf(
                        op("全选", EditOp.SELECT_ALL),
                        op(null, EditOp.DOWN, KeyIcon.DOWN, kind = KeyKind.CHAR),
                        backspace(corner = KeyCorner.NORMAL),
                        op("粘贴", EditOp.PASTE, tone = KeyTone.SKY),
                    ),
                ),
                RowSpec(
                    listOf(
                        fn("返回", KeyAction.ShowLetters, fill = 1f, tone = KeyTone.SAGE, corner = KeyCorner.BOTTOM_LEFT),
                        space(null).copy(fill = 2f),
                        enter(enter, fill = 1f, corner = KeyCorner.BOTTOM_RIGHT),
                    ),
                ),
            ),
        )
    }

    // ------------------------------------------------------------------ symbol panels

    /** A titled run of cells in a symbol panel; [extra] sits at the right end of the title row. */
    class Section(val title: String, val cells: List<KeySpec>, val columns: Int, val extra: KeySpec? = null)

    private fun placeholder() = KeySpec(KeyAction.Text(""), null, KeyKind.SPACE, fill = 1f)

    private fun headerRow(title: String, extra: KeySpec?) = RowSpec(
        listOfNotNull(KeySpec(KeyAction.Text(""), title, KeyKind.HEADER, fill = 1f, labelDp = 11.5f), extra),
        heightDp = 22f,
        gapDp = CELL_GAP_DP,
    )

    private fun gridRows(cells: List<KeySpec>, columns: Int, heightDp: Float): List<RowSpec> =
        cells.chunked(columns).map { chunk ->
            RowSpec(chunk + List(columns - chunk.size) { placeholder() }, heightDp, CELL_GAP_DP)
        }

    /** 返回 · 表情｜颜文字｜符号 · 删除, under every symbol panel. */
    private fun familyRow(family: SymbolFamily) = RowSpec(
        listOf(
            fn("返回", KeyAction.ShowLetters, units = 1.5f, tone = KeyTone.SAGE, corner = KeyCorner.BOTTOM_LEFT),
            KeySpec(
                KeyAction.Family(family),
                kind = KeyKind.SEGMENTED,
                fill = 1f,
                labelDp = 14f,
                segments = SymbolFamily.entries.map { Segment(it.label, KeyAction.Family(it)) },
                selected = family.ordinal,
            ),
            backspace(fill = 0f, corner = KeyCorner.BOTTOM_RIGHT).copy(units = 1.5f),
        ),
    )

    /**
     * One continuously scrolling panel: every tab's sections, each under its title row, then the
     * family row. Tapping a tab scrolls to its section; scrolling moves the tab highlight.
     */
    private fun panel(family: SymbolFamily, tabs: List<List<Section>>, cellDp: Float, scrollKey: String): KeyboardLayout {
        val rows = ArrayList<RowSpec>()
        val starts = ArrayList<Int>()
        for (tab in tabs) {
            starts += rows.size
            for (section in tab) {
                rows += headerRow(section.title, section.extra)
                rows += gridRows(section.cells, section.columns, cellDp)
            }
        }
        return KeyboardLayout(
            rows + familyRow(family),
            scrollRows = rows.size,
            viewportHeightDp = GRID_DP,
            scrollRowGapDp = CELL_GAP_DP,
            sections = starts,
            scrollKey = scrollKey,
        )
    }

    /** An emoji cell showing [shown]; [tones] (plain first, then five skin tones) on a long press. */
    fun emojiCell(shown: String, tones: List<String>) = KeySpec(
        KeyAction.Pick(SymbolFamily.EMOJI, shown),
        shown,
        KeyKind.BARE,
        fill = 1f,
        labelDp = 26f,
        longPress = tones,
        longPressSelected = tones.indexOf(shown).coerceAtLeast(0),
    )

    /** [groups]: (title, cells) with 最近 first; one tab per group. */
    fun emoji(groups: List<kotlin.Pair<String, List<KeySpec>>>, columns: Int): KeyboardLayout =
        panel(
            SymbolFamily.EMOJI,
            groups.map { (title, cells) -> listOf(Section(title, cells, columns)) },
            40f,
            "emoji/$columns",
        )

    fun kaomoji(groups: List<kotlin.Pair<String, List<String>>>, columns: Int): KeyboardLayout =
        panel(
            SymbolFamily.KAOMOJI,
            groups.map { (title, items) ->
                listOf(Section(title, items.map { KeySpec(KeyAction.Pick(SymbolFamily.KAOMOJI, it), it, fill = 1f, labelDp = 15f) }, columns))
            },
            40f,
            "kaomoji/$columns",
        )

    private fun symbolCell(s: String, mono: Boolean, muted: Boolean = false) = KeySpec(
        KeyAction.Pick(SymbolFamily.SYMBOL, s),
        s,
        if (muted) KeyKind.FN else KeyKind.CHAR,
        fill = 1f,
        labelDp = if (s.length > 2) 17f else 21f,
        mono = mono,
        mutedLabel = muted,
        menu = true,
    )

    /**
     * Every symbol category but 全部分区 in one scroll. 常用 opens with 收藏 and 最近 when there are any;
     * [upperPinyin] shows the 拼音 letters in capitals. [columns]: 6 in portrait, more in landscape.
     */
    fun symbols(
        categories: List<SymbolCategory>,
        favorites: List<String>,
        recent: List<String>,
        upperPinyin: Boolean,
        columns: Int,
    ): KeyboardLayout {
        val tabs = categories.mapIndexed { i, cat ->
            val cols = if (cat.columns > 0) cat.columns * (columns / 6).coerceAtLeast(1) else columns
            if (cat.headColumn) {
                val items = if (upperPinyin) cat.items.map { upperOf(it) } else cat.items
                val cells = items.mapIndexed { j, s -> symbolCell(s, cat.mono, muted = j % cat.columns == 0) }
                val chip = KeySpec(
                    KeyAction.ToggleCase,
                    "大写",
                    if (upperPinyin) KeyKind.ACCENT else KeyKind.FN,
                    units = 1.3f,
                    labelDp = 11f,
                )
                listOf(Section("${cat.name} · 每行原字母加四声", cells, cols, chip))
            } else if (i == 0) {
                listOfNotNull(
                    favorites.takeIf { it.isNotEmpty() }?.let { Section("收藏", it.map { s -> symbolCell(s, false) }, cols) },
                    recent.takeIf { it.isNotEmpty() }?.let { Section("最近", it.map { s -> symbolCell(s, false) }, cols) },
                    Section(cat.name, cat.items.map { symbolCell(it, cat.mono) }, cols),
                )
            } else {
                listOf(Section(cat.name, cat.items.map { symbolCell(it, cat.mono) }, cols))
            }
        }
        return panel(SymbolFamily.SYMBOL, tabs, 40f, "symbols/$columns")
    }

    /** 全部分类: every category as a key, the current one highlighted, over the family row. */
    fun symbolPicker(names: List<String>, current: Int, columns: Int): KeyboardLayout {
        val keys = names.mapIndexed { i, name ->
            KeySpec(
                KeyAction.Category(i),
                name,
                if (i == current) KeyKind.ACCENT else KeyKind.CHAR,
                fill = 1f,
                labelDp = 14.5f,
                tone = if (i == current) KeyTone.CORAL else KeyTone.DEFAULT,
            )
        }
        val rows = keys.chunked(columns).map { chunk -> RowSpec(chunk + List(columns - chunk.size) { placeholder() }) }
        return KeyboardLayout(rows + familyRow(SymbolFamily.SYMBOL))
    }

    /**
     * 全部分区: the Unicode block list on the left, the chosen block's characters on the right,
     * like the subset list of Office's symbol dialog.
     */
    fun blocks(names: List<String>, selected: Int, title: String, chars: List<String>, columns: Int): KeyboardLayout {
        val side = names.mapIndexed { i, name ->
            RowSpec(
                listOf(KeySpec(KeyAction.Block(i), name, if (i == selected) KeyKind.LIST_ON else KeyKind.LIST, fill = 1f, labelDp = 13f)),
                heightDp = 28f,
                gapDp = 0f,
            )
        }
        val cells = chars.map { symbolCell(it, false).copy(labelDp = 18f) }
        val rows = listOf(headerRow(title, null)) + gridRows(cells, columns, 30f)
        return KeyboardLayout(
            rows + familyRow(SymbolFamily.SYMBOL),
            scrollRows = rows.size,
            viewportHeightDp = GRID_DP,
            scrollRowGapDp = CELL_GAP_DP,
            side = side,
            sideWidthDp = 104f,
            sideRowGapDp = 2f,
            // The same key for every block: the list keeps its place when another block is picked.
            scrollKey = "blocks/$columns",
        )
    }

    /** Typing a code point in hex (U+2192): digits, 清空, 返回 and 插入. */
    fun hexPad(): KeyboardLayout {
        fun d(c: Char) = KeySpec(KeyAction.HexDigit(c), c.toString(), fill = 1f, labelDp = 21f, mono = true)
        return KeyboardLayout(
            listOf(
                RowSpec("1234AB".map { d(it) }),
                RowSpec("5678CD".map { d(it) }),
                RowSpec("90EF".map { d(it) } + backspace(fill = 2f, corner = KeyCorner.NORMAL)),
                RowSpec(
                    listOf(
                        fn("返回", KeyAction.HexClose, fill = 1f, tone = KeyTone.SAGE, corner = KeyCorner.BOTTOM_LEFT),
                        fn("清空", KeyAction.HexClear, fill = 1f, tone = KeyTone.SKY),
                        KeySpec(KeyAction.HexInsert, "插入", KeyKind.ACCENT, fill = 2f, labelDp = 15f, tone = KeyTone.CORAL, corner = KeyCorner.BOTTOM_RIGHT),
                    ),
                ),
            ),
        )
    }
}
