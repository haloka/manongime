package link.socie.ime.p2p

import android.content.Context
import android.net.nsd.NsdManager
import android.net.nsd.NsdServiceInfo
import android.os.Handler
import android.os.Looper
import android.util.Log
import java.io.File
import java.io.FileOutputStream
import java.nio.charset.StandardCharsets
import java.util.UUID
import java.util.concurrent.atomic.AtomicBoolean
import uniffi.ime_ffi.matchMdnsPeerTagV2

/**
 * Bounded, on-demand NsdManager discovery for `_manongime._udp.` `v2` peers verified via TXT
 * `v=3` & `pv=2` and rotating 15-minute `tag16` HMAC tags (`matchMdnsPeerTagV2`).
 *
 * Single incompatible broadcasts (e.g. legacy `v=2` or forged `pv=99`) are silently ignored with
 * zero persisted state, preventing unauthenticated LAN DoS from poisoning peer state.
 */
object MdnsPeerDiscovery {
    private const val TAG = "CnimeMdns"
    private const val SERVICE_TYPE = "_manongime._udp."
    private const val DEFAULT_TIMEOUT_MS = 2_500L

    internal data class MdnsTxtFields(
        val txtV: String?,
        val txtPv: String?,
        val tag16: String?,
    )

    internal fun extractMdnsTxtFields(attributes: Map<String, ByteArray?>?): MdnsTxtFields {
        if (attributes.isNullOrEmpty()) return MdnsTxtFields(null, null, null)
        fun readKey(target: String): String? {
            val direct = attributes[target]
            val bytes = direct ?: attributes.entries
                .firstOrNull { it.key.equals(target, ignoreCase = true) }
                ?.value
            return bytes?.let { String(it, StandardCharsets.UTF_8) }
        }
        return MdnsTxtFields(
            txtV = readKey("v"),
            txtPv = readKey("pv"),
            tag16 = readKey("tag16"),
        )
    }

    /**
     * Extracts TXT `v`, `pv`, and `tag16`, silently rejecting any broadcast that does not carry
     * exact `v=3` and `pv=2` before invoking [matcher] (typically `matchMdnsPeerTagV2`).
     */
    internal fun matchResolvedMdnsAttributes(
        attributes: Map<String, ByteArray?>?,
        matcher: (txtV: String?, txtPv: String?, tag16: String) -> String?,
    ): String? {
        val fields = extractMdnsTxtFields(attributes)
        val tag16 = fields.tag16?.takeIf { it.isNotEmpty() } ?: return null
        if (!NetProtocolV2Ui.isCompatibleMdnsTxt(fields.txtV, fields.txtPv)) {
            return null
        }
        return matcher(fields.txtV, fields.txtPv, tag16)
    }

    class DiscoveryHandle internal constructor(private val cancelAction: () -> Unit) {
        fun cancel() = cancelAction()
    }

    fun discoverPeerAddr(
        context: Context,
        credentialsJson: ByteArray,
        timeoutMs: Long = DEFAULT_TIMEOUT_MS,
        onFinished: (String?) -> Unit,
    ): DiscoveryHandle {
        val appContext = context.applicationContext
        val credsCopy = credentialsJson.copyOf()
        val credsLock = Any()
        fun wipeCredsLocked() {
            credsCopy.fill(0)
        }

        val nsd = appContext.getSystemService(Context.NSD_SERVICE) as? NsdManager
        if (nsd == null) {
            synchronized(credsLock) { wipeCredsLocked() }
            onFinished(null)
            return DiscoveryHandle {}
        }
        val mainHandler = Handler(Looper.getMainLooper())
        val done = AtomicBoolean(false)
        val pending = ArrayDeque<NsdServiceInfo>()
        var resolving = false

        var discoveryListener: NsdManager.DiscoveryListener? = null
        lateinit var timeoutRunnable: Runnable

        fun stopDiscoveryLocked() {
            mainHandler.removeCallbacks(timeoutRunnable)
            discoveryListener?.let { listener ->
                runCatching { nsd.stopServiceDiscovery(listener) }
            }
        }

        fun finishWith(addr: String?) {
            if (!done.compareAndSet(false, true)) return
            synchronized(credsLock) { wipeCredsLocked() }
            stopDiscoveryLocked()
            onFinished(addr)
        }

        timeoutRunnable = Runnable { finishWith(null) }

        fun resolveNext() {
            val next = synchronized(pending) {
                if (done.get() || resolving || pending.isEmpty()) return
                resolving = true
                pending.removeFirst()
            }
            @Suppress("DEPRECATION")
            val started = runCatching {
                nsd.resolveService(
                    next,
                    object : NsdManager.ResolveListener {
                        override fun onResolveFailed(serviceInfo: NsdServiceInfo, errorCode: Int) {
                            synchronized(pending) { resolving = false }
                            resolveNext()
                        }

                        override fun onServiceResolved(serviceInfo: NsdServiceInfo) {
                            synchronized(pending) { resolving = false }
                            if (done.get()) return
                            val matchedPeerId = matchResolvedMdnsAttributes(serviceInfo.attributes) { txtV, txtPv, tag16 ->
                                synchronized(credsLock) {
                                    if (done.get()) {
                                        null
                                    } else {
                                        matchMdnsPeerTagV2(credsCopy, txtV, txtPv, tag16)
                                    }
                                }
                            }
                            if (matchedPeerId != null) {
                                @Suppress("DEPRECATION")
                                val host = serviceInfo.host
                                val usableHost = host != null &&
                                    !host.isLoopbackAddress &&
                                    !host.isLinkLocalAddress &&
                                    !host.isAnyLocalAddress &&
                                    !host.isMulticastAddress
                                val rawHost = if (usableHost) host?.hostAddress?.substringBefore('%') else null
                                val port = serviceInfo.port
                                if (!rawHost.isNullOrEmpty() && port > 0) {
                                    val formatted = if (':' in rawHost) "[$rawHost]:$port" else "$rawHost:$port"
                                    writePeerAddrAtomically(appContext.filesDir, formatted)
                                    finishWith(formatted)
                                    return
                                }
                            }
                            resolveNext()
                        }
                    },
                )
            }
            if (started.isFailure) {
                synchronized(pending) { resolving = false }
                resolveNext()
            }
        }

        val listener = object : NsdManager.DiscoveryListener {
            override fun onDiscoveryStarted(regType: String) {}

            override fun onServiceFound(serviceInfo: NsdServiceInfo) {
                if (done.get()) return
                synchronized(pending) {
                    if (pending.size < 16) pending.addLast(serviceInfo)
                }
                resolveNext()
            }

            override fun onServiceLost(serviceInfo: NsdServiceInfo) {}

            override fun onDiscoveryStopped(serviceType: String) {}

            override fun onStartDiscoveryFailed(serviceType: String, errorCode: Int) {
                Log.w(TAG, "mDNS discovery start failed: $errorCode")
                finishWith(null)
            }

            override fun onStopDiscoveryFailed(serviceType: String, errorCode: Int) {}
        }
        discoveryListener = listener

        runCatching {
            nsd.discoverServices(SERVICE_TYPE, NsdManager.PROTOCOL_DNS_SD, listener)
        }.onFailure {
            Log.w(TAG, "discoverServices failed", it)
            finishWith(null)
            return DiscoveryHandle {}
        }
        mainHandler.postDelayed(timeoutRunnable, timeoutMs)
        return DiscoveryHandle {
            if (done.compareAndSet(false, true)) {
                synchronized(credsLock) { wipeCredsLocked() }
                stopDiscoveryLocked()
            }
        }
    }

    internal fun writePeerAddrAtomically(filesDir: File, formatted: String) {
        runCatching {
            val target = File(filesDir, "p2p_peer_addr.txt")
            val tmp = File(filesDir, "p2p_peer_addr.txt.${UUID.randomUUID()}.tmp")
            try {
                FileOutputStream(tmp).use { fos ->
                    fos.write(formatted.toByteArray(StandardCharsets.UTF_8))
                    fos.fd.sync()
                }
                if (!tmp.renameTo(target)) {
                    tmp.delete()
                }
            } catch (_: Throwable) {
                tmp.delete()
            }
        }
    }
}
