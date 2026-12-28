package link.socie.ime.p2p

import android.content.Context
import android.net.wifi.WifiManager
import android.os.Build

interface LowLatencyWifiLockHandle {
    fun acquire()
    fun release()
}

class WifiLowLatencyLockGuard(
    private val lockFactory: () -> LowLatencyWifiLockHandle?,
    private val sdkInt: Int = Build.VERSION.SDK_INT,
) {
    private var handle: LowLatencyWifiLockHandle? = null
    private var held: Boolean = false

    @Synchronized
    fun isHeld(): Boolean = held

    @Synchronized
    fun updateState(
        inputViewVisible: Boolean,
        isSensitiveInput: Boolean,
        isLocalOnlyMode: Boolean,
        activeChannel: String?,
    ): Boolean {
        val shouldHold = shouldHoldLowLatencyLock(
            sdkInt = sdkInt,
            inputViewVisible = inputViewVisible,
            isSensitiveInput = isSensitiveInput,
            isLocalOnlyMode = isLocalOnlyMode,
            activeChannel = activeChannel,
        )
        if (shouldHold) {
            if (!held) {
                val h = handle ?: runCatching { lockFactory() }.getOrNull().also { handle = it }
                if (h != null) {
                    val acquired = runCatching { h.acquire() }.isSuccess
                    held = acquired
                }
            }
        } else {
            releaseLocked()
        }
        return held
    }

    @Synchronized
    fun forceRelease() {
        releaseLocked()
    }

    private fun releaseLocked() {
        if (held) {
            held = false
            runCatching { handle?.release() }
        }
    }

    companion object {
        private const val LOCK_TAG = "MaNongIme:P2pDirectLowLatency"

        fun shouldHoldLowLatencyLock(
            sdkInt: Int,
            inputViewVisible: Boolean,
            isSensitiveInput: Boolean,
            isLocalOnlyMode: Boolean,
            activeChannel: String?,
        ): Boolean {
            return sdkInt >= Build.VERSION_CODES.Q &&
                inputViewVisible &&
                !isSensitiveInput &&
                !isLocalOnlyMode &&
                PeerChannelLabels.isDirectChannel(activeChannel)
        }

        fun createSystem(context: Context): WifiLowLatencyLockGuard {
            val appCtx = context.applicationContext
            return WifiLowLatencyLockGuard(
                lockFactory = {
                    if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.Q) {
                        val wm = appCtx.getSystemService(Context.WIFI_SERVICE) as? WifiManager
                        wm?.createWifiLock(WifiManager.WIFI_MODE_FULL_LOW_LATENCY, LOCK_TAG)
                            ?.apply { setReferenceCounted(false) }
                            ?.let { sysLock ->
                                object : LowLatencyWifiLockHandle {
                                    override fun acquire() = sysLock.acquire()
                                    override fun release() {
                                        if (sysLock.isHeld) {
                                            sysLock.release()
                                        }
                                    }
                                }
                            }
                    } else {
                        null
                    }
                },
            )
        }
    }
}
