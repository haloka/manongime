package link.socie.ime

import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertTrue
import org.junit.Test

class PinyinTonesAndSymbolsTest {

    @Test
    fun tonelessNormalizesToneMarksAndUmlaut() {
        assertEquals("zhong", PinyinTones.toneless("zhōng"))
        assertEquals("guo", PinyinTones.toneless("guó"))
        assertEquals("nv", PinyinTones.toneless("nǚ"))
        assertEquals("lv", PinyinTones.toneless("lǜ"))
    }

    @Test
    fun zhuyinConvertsCommonAndSpecialSyllables() {
        assertEquals("ㄓㄨㄥ", PinyinTones.zhuyin("zhōng"))
        assertEquals("ㄍㄨㄛˊ", PinyinTones.zhuyin("guó"))
        assertEquals("ㄋㄧˇ", PinyinTones.zhuyin("nǐ"))
        assertEquals("ㄏㄠˇ", PinyinTones.zhuyin("hǎo"))
        assertEquals("ㄦˊ", PinyinTones.zhuyin("ér"))
        assertEquals("˙ㄉㄜ", PinyinTones.zhuyin("de"))
        assertEquals("ㄌㄩˋ", PinyinTones.zhuyin("lǜ"))
    }

    @Test
    fun symbolDataTablesArePopulatedAndWellFormed() {
        assertTrue(SymbolData.CATEGORIES.size >= 10)
        assertTrue(SymbolData.KAOMOJI.size >= 6)
        assertTrue(SymbolData.ACCENTS.containsKey('a'))
        assertTrue(SymbolData.PINYIN_SYMBOLS.containsKey("jiantou"))
        assertTrue(SymbolData.BLOCKS.size >= 20)
        assertTrue(SymbolData.CATEGORY_BLOCKS in SymbolData.CATEGORIES.indices)
        SymbolData.CATEGORIES.forEachIndexed { idx, cat ->
            if (idx == SymbolData.CATEGORY_BLOCKS) {
                assertTrue("全部分区 uses BLOCKS rather than flat items", cat.items.isEmpty())
            } else {
                assertFalse("Category ${cat.name} must not be empty", cat.items.isEmpty())
            }
        }
    }
}
