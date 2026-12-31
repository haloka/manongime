package link.socie.ime.p2p

import java.io.IOException
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertTrue
import org.junit.Test
import uniffi.ime_ffi.InputFieldClass

class Wave3LifecycleAndCrdtSyncTest {

    private class RecordingLifecycleHooks : SensitiveP2pLifecycleCoordinator.Hooks {
        val rustSensitiveCalls = ArrayList<Boolean>()
        var cutoffCount = 0
        var screenOffSuspendCount = 0

        override fun setRustSensitiveInputContext(isSensitive: Boolean) {
            rustSensitiveCalls += isSensitive
        }

        override fun cutoffSensitiveP2p() {
            cutoffCount += 1
        }

        override fun onScreenOffSuspendP2p() {
            screenOffSuspendCount += 1
        }
    }

    @Test
    fun hardwareKeyboardPasswordFocusOnStartInputCutsOffP2pImmediatelyWithoutInputView() {
        val hooks = RecordingLifecycleHooks()
        val coord = SensitiveP2pLifecycleCoordinator(hooks)

        // External Bluetooth/USB keyboard focuses a password field: only onStartInput fires.
        coord.onInputContextChanged(sensitive = true, fieldClass = InputFieldClass.PASSWORD)

        assertTrue(coord.isSensitiveInput)
        assertTrue(coord.effectiveSensitiveContext)
        assertEquals(listOf(true), hooks.rustSensitiveCalls)
        assertEquals(1, hooks.cutoffCount)
        assertFalse(coord.shouldAllowPrewarm(InputFieldClass.PASSWORD, isLocalOnly = false))
        assertFalse(coord.shouldAllowPrewarm(InputFieldClass.NORMAL, isLocalOnly = false))

        // Leaving password field back to normal editor re-enables non-sensitive state.
        coord.onInputContextChanged(sensitive = false, fieldClass = InputFieldClass.NORMAL)
        assertFalse(coord.isSensitiveInput)
        assertFalse(coord.effectiveSensitiveContext)
        assertEquals(listOf(true, false), hooks.rustSensitiveCalls)
        assertTrue(coord.shouldAllowPrewarm(InputFieldClass.NORMAL, isLocalOnly = false))
        assertFalse(coord.shouldAllowPrewarm(InputFieldClass.NORMAL, isLocalOnly = true))
    }

    @Test
    fun softKeyboardShowPermitsPrewarmOnlyForNonSensitiveScreenOnEditors() {
        val hooks = RecordingLifecycleHooks()
        val coord = SensitiveP2pLifecycleCoordinator(hooks)

        assertTrue(coord.onInputViewShown(sensitive = false, fieldClass = InputFieldClass.NORMAL))
        assertEquals(listOf(false), hooks.rustSensitiveCalls)
        assertEquals(0, hooks.cutoffCount)

        // Switching to password/incognito input view blocks prewarm and triggers cutoff.
        assertFalse(coord.onInputViewShown(sensitive = true, fieldClass = InputFieldClass.PASSWORD))
        assertEquals(listOf(false, true), hooks.rustSensitiveCalls)
        assertEquals(1, hooks.cutoffCount)
    }

    @Test
    fun screenOffSuspendsP2pWithSensitiveEpochAndScreenOnRespectsStickySensitivity() {
        val hooks = RecordingLifecycleHooks()
        val coord = SensitiveP2pLifecycleCoordinator(hooks)

        // 1. Normal field -> screen off -> immediately asserts Rust sensitive cutoff + suspend.
        coord.onInputContextChanged(sensitive = false, fieldClass = InputFieldClass.NORMAL)
        coord.onScreenOff()
        assertTrue(coord.isScreenOff)
        assertTrue(coord.effectiveSensitiveContext)
        assertEquals(listOf(false, true), hooks.rustSensitiveCalls)
        assertEquals(1, hooks.screenOffSuspendCount)
        assertFalse(coord.shouldAllowPrewarm(InputFieldClass.NORMAL, isLocalOnly = false))
        assertFalse(coord.onInputViewShown(sensitive = false, fieldClass = InputFieldClass.NORMAL))

        // Screen back on in non-sensitive context clears Rust sensitive flag cleanly.
        coord.onScreenOn()
        assertFalse(coord.isScreenOff)
        assertFalse(coord.effectiveSensitiveContext)
        assertEquals(false, hooks.rustSensitiveCalls.last())
        assertTrue(coord.shouldAllowPrewarm(InputFieldClass.NORMAL, isLocalOnly = false))

        // 2. Sticky password field -> screen off -> screen on MUST stay sensitive until normal editor binds.
        coord.onInputContextChanged(sensitive = true, fieldClass = InputFieldClass.PASSWORD)
        coord.onScreenOff()
        coord.onScreenOn()
        assertFalse(coord.isScreenOff)
        assertTrue(coord.isSensitiveInput)
        assertTrue(coord.effectiveSensitiveContext)
        assertEquals(true, hooks.rustSensitiveCalls.last())
        assertFalse(coord.shouldAllowPrewarm(InputFieldClass.NORMAL, isLocalOnly = false))
    }

    @Test
    fun crdtV3CommitHelperFlushesBeforeSyncAndCommitsWatermarksOnlyAfterEncryptedSave() {
        val events = ArrayList<String>()
        var dirty = true
        var nextSeq = 10uL

        val result = CrdtV3SyncCommitHelper.runWithCrashSafePersistence(
            hasDirty = { dirty },
            exportSnapshot = {
                val seq = nextSeq
                events += "export:$seq"
                seq to byteArrayOf(seq.toByte())
            },
            saveEncryptedSnapshot = { bytes ->
                events += "save:${bytes[0]}"
            },
            markSaved = { seq ->
                events += "markSaved:$seq"
                dirty = false
            },
            runSync = {
                events += "sync"
                nextSeq = 11uL
                dirty = true
                true
            },
            didSyncChange = { it },
        )

        assertTrue(result)
        assertEquals(
            listOf(
                "export:10",
                "save:10",
                "markSaved:10",
                "sync",
                "export:11",
                "save:11",
                "markSaved:11",
            ),
            events,
        )
    }

    @Test
    fun crdtV3CommitHelperDoesNotAdvanceWatermarksWhenPostSyncEncryptedSaveFails() {
        val events = ArrayList<String>()
        var dirty = false
        var threw = false

        try {
            CrdtV3SyncCommitHelper.runWithCrashSafePersistence(
                hasDirty = { dirty },
                exportSnapshot = {
                    events += "export:20"
                    20uL to byteArrayOf(20)
                },
                saveEncryptedSnapshot = {
                    events += "save:fail"
                    throw IOException("disk full")
                },
                markSaved = { seq ->
                    events += "markSaved:$seq"
                },
                runSync = {
                    events += "sync"
                    dirty = true
                    true
                },
                didSyncChange = { it },
            )
        } catch (_: IOException) {
            threw = true
        }

        assertTrue(threw)
        assertEquals(listOf("sync", "export:20", "save:fail"), events)
    }

    @Test
    fun crdtV3CommitHelperAbortsSyncIfPreSyncFlushFails() {
        val events = ArrayList<String>()
        var threw = false

        try {
            CrdtV3SyncCommitHelper.runWithCrashSafePersistence(
                hasDirty = { true },
                exportSnapshot = {
                    events += "export:1"
                    1uL to byteArrayOf(1)
                },
                saveEncryptedSnapshot = {
                    events += "save:fail"
                    throw IOException("keystore locked")
                },
                markSaved = { seq ->
                    events += "markSaved:$seq"
                },
                runSync = {
                    events += "sync"
                    true
                },
                didSyncChange = { it },
            )
        } catch (_: IOException) {
            threw = true
        }

        assertTrue(threw)
        assertEquals(listOf("export:1", "save:fail"), events)
    }

    @Test
    fun initialNonInteractiveScreenStateBlocksPrewarmAndForceReconnectUntilScreenOn() {
        val hooks = RecordingLifecycleHooks()
        val coord = SensitiveP2pLifecycleCoordinator(hooks)

        // Service restarted while screen is already off -> misses earlier ACTION_SCREEN_OFF.
        coord.syncInitialScreenInteractive(isInteractive = false)
        assertTrue(coord.isScreenOff)
        assertTrue(coord.effectiveSensitiveContext)
        assertEquals(listOf(true), hooks.rustSensitiveCalls)
        assertFalse(coord.shouldAllowPrewarm(InputFieldClass.NORMAL, isLocalOnly = false))
        assertFalse(coord.shouldAllowForceReconnect(isLocalOnly = false))

        // Screen turns on -> unlocks force reconnect & prewarm for non-sensitive non-local mode.
        coord.onScreenOn()
        assertFalse(coord.isScreenOff)
        assertEquals(listOf(true, false), hooks.rustSensitiveCalls)
        assertTrue(coord.shouldAllowForceReconnect(isLocalOnly = false))
        assertFalse(coord.shouldAllowForceReconnect(isLocalOnly = true))

        // Sensitive password field also blocks force reconnect.
        coord.onInputContextChanged(sensitive = true, fieldClass = InputFieldClass.PASSWORD)
        assertFalse(coord.shouldAllowForceReconnect(isLocalOnly = false))
    }
}
