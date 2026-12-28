package link.socie.ime.p2p

import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertTrue
import org.junit.Test

class WifiLowLatencyLockGuardTest {

    private class FakeWifiLockHandle(
        var throwOnAcquire: Boolean = false,
        var throwOnRelease: Boolean = false,
    ) : LowLatencyWifiLockHandle {
        var acquireCount = 0
        var releaseCount = 0
        var currentlyHeld = false

        override fun acquire() {
            acquireCount += 1
            if (throwOnAcquire) {
                throw SecurityException("simulated OEM acquire failure")
            }
            currentlyHeld = true
        }

        override fun release() {
            releaseCount += 1
            if (throwOnRelease) {
                throw RuntimeException("simulated OEM release failure")
            }
            currentlyHeld = false
        }
    }

    @Test
    fun api28IsStrictNoOpAndNeverCreatesLock() {
        var factoryCalls = 0
        val guard = WifiLowLatencyLockGuard(
            lockFactory = {
                factoryCalls += 1
                FakeWifiLockHandle()
            },
            sdkInt = 28,
        )

        for (channel in listOf("LAN", "IPv6", "STUN")) {
            assertFalse(
                guard.updateState(
                    inputViewVisible = true,
                    isSensitiveInput = false,
                    isLocalOnlyMode = false,
                    activeChannel = channel,
                ),
            )
            assertFalse(guard.isHeld())
        }
        assertEquals(0, factoryCalls)
        guard.forceRelease()
        assertFalse(guard.isHeld())
    }

    @Test
    fun api29PlusAcquiresAcrossAllThreeDirectChannelsIdempotently() {
        val fake = FakeWifiLockHandle()
        var factoryCalls = 0
        val guard = WifiLowLatencyLockGuard(
            lockFactory = {
                factoryCalls += 1
                fake
            },
            sdkInt = 29,
        )

        // Acquire on LAN
        assertTrue(guard.updateState(true, false, false, "LAN"))
        assertTrue(guard.isHeld())
        assertTrue(fake.currentlyHeld)
        assertEquals(1, factoryCalls)
        assertEquals(1, fake.acquireCount)
        assertEquals(0, fake.releaseCount)

        // Switching across direct channels (LAN -> IPv6 -> STUN) or repeated updates stay held without re-acquiring.
        assertTrue(guard.updateState(true, false, false, "IPv6"))
        assertTrue(guard.updateState(true, false, false, "STUN"))
        assertTrue(guard.updateState(true, false, false, "STUN"))
        assertEquals(1, factoryCalls)
        assertEquals(1, fake.acquireCount)
        assertEquals(0, fake.releaseCount)
    }

    @Test
    fun releasesImmediatelyOnHiddenKeyboardSafe001LocalOnlyRelayDisconnectAndForceRelease() {
        val fake = FakeWifiLockHandle()
        val guard = WifiLowLatencyLockGuard(lockFactory = { fake }, sdkInt = 35)

        // 1. Keyboard hidden releases immediately (zero background battery draw).
        assertTrue(guard.updateState(true, false, false, "LAN"))
        assertFalse(guard.updateState(false, false, false, "LAN"))
        assertFalse(guard.isHeld())
        assertEquals(1, fake.acquireCount)
        assertEquals(1, fake.releaseCount)
        // Repeated hidden / release calls are idempotent (no double release).
        assertFalse(guard.updateState(false, false, false, "LAN"))
        guard.forceRelease()
        assertEquals(1, fake.releaseCount)

        // 2. SAFE-001 sensitive input (password / incognito) releases immediately.
        assertTrue(guard.updateState(true, false, false, "IPv6"))
        assertEquals(2, fake.acquireCount)
        assertFalse(guard.updateState(true, true, false, "IPv6"))
        assertFalse(guard.isHeld())
        assertEquals(2, fake.releaseCount)

        // 3. LOCAL_ONLY mode releases immediately.
        assertTrue(guard.updateState(true, false, false, "STUN"))
        assertEquals(3, fake.acquireCount)
        assertFalse(guard.updateState(true, false, true, "STUN"))
        assertFalse(guard.isHeld())
        assertEquals(3, fake.releaseCount)

        // 4. Switching to RELAY releases immediately.
        assertTrue(guard.updateState(true, false, false, "LAN"))
        assertEquals(4, fake.acquireCount)
        assertFalse(guard.updateState(true, false, false, "RELAY"))
        assertFalse(guard.isHeld())
        assertEquals(4, fake.releaseCount)

        // 5. Disconnecting (activeChannel == null) releases immediately.
        assertTrue(guard.updateState(true, false, false, "LAN"))
        assertEquals(5, fake.acquireCount)
        assertFalse(guard.updateState(true, false, false, null))
        assertFalse(guard.isHeld())
        assertEquals(5, fake.releaseCount)

        // 6. forceRelease() (e.g. onFinishInputView / sleepRunnable / onDestroy) releases once idempotently.
        assertTrue(guard.updateState(true, false, false, "LAN"))
        assertEquals(6, fake.acquireCount)
        guard.forceRelease()
        assertFalse(guard.isHeld())
        assertEquals(6, fake.releaseCount)
        guard.forceRelease()
        assertEquals(6, fake.releaseCount)
    }

    @Test
    fun exceptionsInFactoryAcquireAndReleaseDoNotCrashOrPoisonState() {
        var shouldFailFactory = true
        val fake = FakeWifiLockHandle(throwOnAcquire = true, throwOnRelease = true)
        var factoryCalls = 0
        val guard = WifiLowLatencyLockGuard(
            lockFactory = {
                factoryCalls += 1
                if (shouldFailFactory) throw IllegalStateException("wifi service unavailable")
                fake
            },
            sdkInt = 31,
        )

        // 1. Factory throws -> does not crash, remains unheld, and retries on next valid transition.
        assertFalse(guard.updateState(true, false, false, "LAN"))
        assertFalse(guard.isHeld())
        assertEquals(1, factoryCalls)

        // 2. Factory succeeds, but acquire() throws -> does not crash, remains unheld.
        shouldFailFactory = false
        assertFalse(guard.updateState(true, false, false, "LAN"))
        assertFalse(guard.isHeld())
        assertEquals(2, factoryCalls)
        assertEquals(1, fake.acquireCount)
        assertEquals(0, fake.releaseCount)

        // 3. acquire() subsequently succeeds -> becomes held without recreating handle.
        fake.throwOnAcquire = false
        assertTrue(guard.updateState(true, false, false, "LAN"))
        assertTrue(guard.isHeld())
        assertEquals(2, factoryCalls)
        assertEquals(2, fake.acquireCount)

        // 4. release() throws -> does not crash AND clears held state so guard is never wedged.
        assertFalse(guard.updateState(true, false, false, "RELAY"))
        assertFalse(guard.isHeld())
        assertEquals(1, fake.releaseCount)

        // Repeated release does not invoke handle.release() again because held is already false.
        guard.forceRelease()
        assertEquals(1, fake.releaseCount)

        // Guard remains usable after recovery.
        fake.throwOnRelease = false
        assertTrue(guard.updateState(true, false, false, "IPv6"))
        assertTrue(guard.isHeld())
        assertEquals(3, fake.acquireCount)
        guard.forceRelease()
        assertFalse(guard.isHeld())
        assertEquals(2, fake.releaseCount)
    }

    @Test
    fun returningFromSafe001OrLocalOnlyWithClearedChannelDoesNotReacquireUntilDirectReconnects() {
        val fake = FakeWifiLockHandle()
        val guard = WifiLowLatencyLockGuard(lockFactory = { fake }, sdkInt = 35)

        // Scenario A: Active LAN -> SAFE-001 sensitive field clears peer -> return to normal field stays unheld
        // until a real direct channel reconnects (and stays unheld if reconnect lands on RELAY).
        assertTrue(guard.updateState(true, false, false, "LAN"))
        assertEquals(1, fake.acquireCount)
        assertFalse(guard.updateState(true, true, false, null))
        assertFalse(guard.isHeld())
        assertEquals(1, fake.releaseCount)
        assertFalse(guard.updateState(true, false, false, null))
        assertFalse(guard.isHeld())
        assertEquals(1, fake.acquireCount)
        assertFalse(guard.updateState(true, false, false, "RELAY"))
        assertFalse(guard.isHeld())
        assertEquals(1, fake.acquireCount)
        assertTrue(guard.updateState(true, false, false, "LAN"))
        assertTrue(guard.isHeld())
        assertEquals(2, fake.acquireCount)

        // Scenario B: Active LAN -> LOCAL_ONLY clears peer -> switching back to collaborative stays unheld
        // until a direct channel (IPv6) is actually established.
        assertFalse(guard.updateState(true, false, true, null))
        assertFalse(guard.isHeld())
        assertEquals(2, fake.releaseCount)
        assertFalse(guard.updateState(true, false, false, null))
        assertFalse(guard.isHeld())
        assertEquals(2, fake.acquireCount)
        assertTrue(guard.updateState(true, false, false, "IPv6"))
        assertTrue(guard.isHeld())
        assertEquals(3, fake.acquireCount)
    }
}
