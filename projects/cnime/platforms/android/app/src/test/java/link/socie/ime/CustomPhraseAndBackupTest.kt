package link.socie.ime

import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertTrue
import org.junit.Test

class CustomPhraseAndBackupTest {

    @Test
    fun customPhraseStoreNormalizesDeduplicatesMatchesAndRoundTrips() {
        var list = emptyList<CustomPhrase>()
        list = CustomPhraseStore.upsert(list, "  YX! ", "me@example.com", rank = 2)
        list = CustomPhraseStore.upsert(list, "yx", "me@example.com", rank = 1)
        list = CustomPhraseStore.upsert(list, "dz", "北京市海淀区中关村", rank = 1)
        list = CustomPhraseStore.upsert(list, "!!!", "ignored", rank = 1)
        list = CustomPhraseStore.upsert(list, "blank", "   ", rank = 1)

        assertEquals(2, list.size)
        val matched = CustomPhraseStore.matchExact(list, "y'x")
        assertEquals(1, matched.size)
        assertEquals("me@example.com", matched[0].text)
        assertEquals(1, matched[0].rank)

        val json = CustomPhraseStore.encodeJson(list)
        val decoded = CustomPhraseStore.decodeJson(json)
        assertEquals(list, decoded)

        val removed = CustomPhraseStore.remove(decoded, "YX", "me@example.com")
        assertEquals(1, removed.size)
        assertEquals("dz", removed[0].abbr)
    }

    @Test
    fun customPhraseStoreHandlesMalformedJsonAndCapGracefully() {
        assertTrue(CustomPhraseStore.decodeJson(null).isEmpty())
        assertTrue(CustomPhraseStore.decodeJson("").isEmpty())
        assertTrue(CustomPhraseStore.decodeJson("{not-json").isEmpty())
        assertTrue(CustomPhraseStore.decodeJson("{\"wrong\":\"root\"}").isEmpty())

        var list = emptyList<CustomPhrase>()
        for (i in 1..220) {
            list = CustomPhraseStore.upsert(list, "p$i", "phrase-$i", rank = 1)
        }
        assertEquals(CustomPhraseStore.MAX_ENTRIES, list.size)
    }

    @Test
    fun backupRoundTripPreservesAllSettingsAndEscapedUnicodeStrings() {
        val original = AndroidBackupData(
            appVersion = "0.1.0",
            skin = 4,
            themeMode = 2,
            zhLayout = 1,
            heightPreset = KeyHeightPreset.COMFORTABLE,
            runMode = 2,
            haptics = false,
            sound = true,
            halfPunct = true,
            pinyinSymbols = false,
            ruby = true,
            learning = false,
            nextWord = false,
            doubleSpacePeriod = false,
            undoCommit = false,
            inlineComposing = false,
            traditionalOutput = true,
            fuzzyInitials = true,
            fuzzyFinals = true,
            favorites = listOf("→", "★", "「」"),
            customPhrases = listOf(
                CustomPhrase("sig", "Line 1\n\"Quoted\" \\ Path", rank = 2),
                CustomPhrase("yx", "dev@socie.link", rank = 1),
            ),
        )

        val json = AndroidSettingsBackup.encode(original)
        // Security invariant: backup JSON must never contain credential, clipboard, or key fields.
        assertFalse(json.contains("clipboardSync"))
        assertFalse(json.contains("credentials"))
        assertFalse(json.contains("private"))
        assertFalse(json.contains("mldsa"))
        assertFalse(json.contains("token"))

        val restored = AndroidSettingsBackup.decode(json).getOrThrow()
        assertEquals(original, restored)
    }

    @Test
    fun backupDecoderClampsOutOfRangeValuesAndRejectsBadSchemas() {
        val outOfBounds = """
            {
              "schema": "cnime-android-backup-v1",
              "skin": 999,
              "themeMode": -5,
              "zhLayout": 42,
              "heightPreset": 99,
              "runMode": -1,
              "traditionalOutput": true,
              "favorites": ["→", "bad\nline", "→", ""],
              "customPhrases": [{"abbr": "HI", "text": "Hello", "rank": 99}]
            }
        """.trimIndent()
        val parsed = AndroidSettingsBackup.decode(outOfBounds).getOrThrow()
        assertEquals(AndroidSettingsBackup.MAX_SKIN_INDEX, parsed.skin)
        assertEquals(0, parsed.themeMode)
        assertEquals(1, parsed.zhLayout)
        assertEquals(KeyHeightPreset.COMFORTABLE, parsed.heightPreset)
        assertEquals(0, parsed.runMode)
        assertTrue(parsed.traditionalOutput)
        assertEquals(listOf("→"), parsed.favorites)
        assertEquals(listOf(CustomPhrase("hi", "Hello", CustomPhraseStore.MAX_RANK)), parsed.customPhrases)

        assertTrue(AndroidSettingsBackup.decode("{\"schema\":\"unknown-v99\"}").isFailure)
        assertTrue(AndroidSettingsBackup.decode("{broken").isFailure)
        assertTrue(AndroidSettingsBackup.decode("[]").isFailure)
    }

    @Test
    fun backupUndoCommitDefaultsFalseAndRoundTripsExplicitTrue() {
        assertFalse(AndroidBackupData().undoCommit)

        val omittedJson = """{"schema":"cnime-android-backup-v1"}"""
        val omitted = AndroidSettingsBackup.decode(omittedJson).getOrThrow()
        assertFalse(omitted.undoCommit)

        val optedIn = AndroidBackupData(undoCommit = true)
        val encoded = AndroidSettingsBackup.encode(optedIn)
        val restored = AndroidSettingsBackup.decode(encoded).getOrThrow()
        assertTrue(restored.undoCommit)
    }

    @Test
    fun customPhraseStoreT9DirectIndexMatchesFullDigitsJianpinAndLockedSyllables() {
        var list = emptyList<CustomPhrase>()
        list = CustomPhraseStore.upsert(list, "anquantiaoshi", "安全调试", rank = 1)
        list = CustomPhraseStore.upsert(list, "aqts", "安全调试（简拼）", rank = 1)
        list = CustomPhraseStore.upsert(list, "anquantiaoshi", "安全调试备选", rank = 3)
        list = CustomPhraseStore.upsert(list, "p1", "non-alpha-excluded", rank = 1)
        list = CustomPhraseStore.upsert(list, "a_b", "underscore-excluded", rank = 1)

        assertEquals("2678268426744", CustomPhraseStore.abbrToT9Digits("anquantiaoshi"))
        assertEquals("2787", CustomPhraseStore.abbrToT9Digits("aqts"))
        assertEquals(null, CustomPhraseStore.abbrToT9Digits("p1"))
        assertEquals(null, CustomPhraseStore.abbrToT9Digits("a_b"))
        assertEquals(null, CustomPhraseStore.abbrToT9Digits(""))

        val index = CustomPhraseStore.buildT9Index(list)
        assertEquals(2, index.size)

        // 1) Continuous full T9 digits (`2678268426744`) hit both entries in ascending rank order.
        val full = CustomPhraseStore.matchT9(list, emptyList(), "2678268426744", index)
        assertEquals(listOf("安全调试", "安全调试备选"), full.map { it.text })

        // 2) Forced separators (`'`, `-`, `1`) are stripped cleanly.
        val separated = CustomPhraseStore.matchT9(list, emptyList(), "26'7826-84261744", index)
        assertEquals(listOf("安全调试", "安全调试备选"), separated.map { it.text })

        // 3) Jianpin digits (`2787`) hit `aqts` directly.
        val jianpin = CustomPhraseStore.matchT9(list, emptyList(), "2787", index)
        assertEquals(listOf("安全调试（简拼）"), jianpin.map { it.text })

        // 4) Locked leading syllable (`["an"]` + `"78268426744"`) matches `anquantiaoshi`, while a
        //    same-digit conflicting locked syllable (`["bo"]` + `"78268426744"`) does NOT falsely hit.
        val lockedMatch = CustomPhraseStore.matchT9(list, listOf("an"), "78268426744", index)
        assertEquals(listOf("安全调试", "安全调试备选"), lockedMatch.map { it.text })
        val lockedConflict = CustomPhraseStore.matchT9(list, listOf("bo"), "78268426744", index)
        assertTrue(lockedConflict.isEmpty())

        // 5) Invalid non-T9 digits or empty query return empty.
        assertTrue(CustomPhraseStore.matchT9(list, emptyList(), "0", index).isEmpty())
        assertTrue(CustomPhraseStore.matchT9(list, emptyList(), "", index).isEmpty())

        // 6) Direct CustomPhrase with mixed-case abbr matches case-insensitively with locked syllable.
        val mixed = listOf(CustomPhrase("AnQuan", "安全", rank = 1))
        val mixedIdx = CustomPhraseStore.buildT9Index(mixed)
        assertEquals(listOf("安全"), CustomPhraseStore.matchT9(mixed, listOf("an"), "7826", mixedIdx).map { it.text })
    }
}
