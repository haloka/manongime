package link.socie.ime.p2p

import android.content.Context
import android.net.ConnectivityManager
import android.net.Network
import android.net.NetworkCapabilities
import uniffi.ime_ffi.InputFieldClass
import uniffi.ime_ffi.LocalNetworkInterfaceFfi

/**
 * Collects local network interface snapshots from Android [ConnectivityManager] (`getLinkProperties`
 * + `NetworkCapabilities.hasTransport(TRANSPORT_VPN)`) and converts them to [LocalNetworkInterfaceFfi]
 * for Rust-side Tier-A / strict `TUN AND` Tier-B Overlay filtering.
 *
 * `SAFE-001`: Never logs raw IP addresses and is only invoked in non-sensitive, non-local-only mode.
 */
object LocalNetworkInterfaceCollector {

    data class RawNetworkSnapshot(
        val interfaceName: String?,
        val hasVpnTransport: Boolean,
        val hostAddresses: List<String>,
    )

    /**
     * Pure-JVM conversion from raw OS network snapshots into normalized [LocalNetworkInterfaceFfi]
     * records. Strictly preserves [RawNetworkSnapshot.hasVpnTransport] as `isVpnOrTun` without
     * ever guessing VPN/TUN status from IP prefixes (e.g. cellular CGNAT `100.64.0.0/10` stays
     * `isVpnOrTun = false`).
     */
    fun toFfiInterfaces(snapshots: List<RawNetworkSnapshot>): List<LocalNetworkInterfaceFfi> {
        if (snapshots.isEmpty()) return emptyList()
        val grouped = LinkedHashMap<Pair<String, Boolean>, LinkedHashSet<String>>()
        for (snap in snapshots) {
            val name = snap.interfaceName?.trim()?.takeIf { it.isNotEmpty() } ?: "unknown"
            val cleaned = snap.hostAddresses
                .asSequence()
                .map { it.substringBefore('%').trim() }
                .filter { it.isNotEmpty() }
                .toList()
            if (cleaned.isEmpty()) continue
            val key = name to snap.hasVpnTransport
            val bucket = grouped.getOrPut(key) { LinkedHashSet() }
            bucket.addAll(cleaned)
        }
        return grouped.entries.map { (key, addrs) ->
            LocalNetworkInterfaceFfi(
                name = key.first,
                isVpnOrTun = key.second,
                ipAddrs = addrs.toList(),
            )
        }
    }

    fun collectFromConnectivityManager(context: Context): List<LocalNetworkInterfaceFfi> {
        val cm = context.applicationContext.getSystemService(Context.CONNECTIVITY_SERVICE) as? ConnectivityManager
            ?: return emptyList()
        val networks = LinkedHashSet<Network>()
        runCatching { cm.activeNetwork }?.getOrNull()?.let { networks.add(it) }
        @Suppress("DEPRECATION")
        runCatching { cm.allNetworks }.getOrNull()?.let { networks.addAll(it) }
        if (networks.isEmpty()) return emptyList()

        val snapshots = ArrayList<RawNetworkSnapshot>(networks.size)
        for (net in networks) {
            val lp = runCatching { cm.getLinkProperties(net) }.getOrNull() ?: continue
            val caps = runCatching { cm.getNetworkCapabilities(net) }.getOrNull()
            val hasVpn = caps?.hasTransport(NetworkCapabilities.TRANSPORT_VPN) == true
            val addrs = lp.linkAddresses.mapNotNull { it.address?.hostAddress }
            snapshots.add(
                RawNetworkSnapshot(
                    interfaceName = lp.interfaceName,
                    hasVpnTransport = hasVpn,
                    hostAddresses = addrs,
                ),
            )
        }
        return toFfiInterfaces(snapshots)
    }
}

/**
 * Pure-JVM coordinator for Wave 4B `IdleBackground` 15s idle keep-alive cutoff (`notifyKeyboardShown`,
 * `notifyKeyboardHidden`, and `tickP2pIdleCutoff`).
 *
 * Ensures:
 * - Keyboard hide immediately transitions Rust `PathOrchestrator` into `IdleBackground` and arms
 *   a 15s cutoff check;
 * - In-flight CRDT sync defers the cutoff until sync finishes (never tearing down mid-sync);
 * - Showing the keyboard or entering sensitive/screen-off mode cancels any pending cutoff timer;
 * - Once `tickP2pIdleCutoff()` closes the idle QUIC connection (stopping Quinn keep-alive packets),
 *   local active peer UI/Wi-Fi locks are cleared cleanly.
 */
class P2pIdleCutoffCoordinator(
    private val scheduler: PeerLinkStateCoordinator.RetryScheduler,
    private val hooks: Hooks,
) {
    interface Hooks {
        fun isInputViewVisible(): Boolean
        fun isCrdtSyncInFlight(): Boolean
        fun hasActivePeer(): Boolean
        fun notifyRustKeyboardShown(inputClass: InputFieldClass)
        fun notifyRustKeyboardHidden()
        fun tickRustIdleCutoff(onResult: (closed: Boolean) -> Unit)
        fun onIdleCutoffClosed()
    }

    private var pendingCheck: Runnable? = null
    private var retryCount: Int = 0
    private var destroyed: Boolean = false

    val hasPendingCheck: Boolean
        get() = pendingCheck != null

    fun onKeyboardShown(inputClass: InputFieldClass) {
        if (destroyed) return
        cancelPendingCheck()
        hooks.notifyRustKeyboardShown(inputClass)
    }

    fun onKeyboardHidden() {
        if (destroyed) return
        cancelPendingCheck()
        hooks.notifyRustKeyboardHidden()
        scheduleCheck(IDLE_CUTOFF_DELAY_MS)
    }

    fun cancelPendingCheck() {
        pendingCheck?.let { scheduler.removeCallbacks(it) }
        pendingCheck = null
        retryCount = 0
    }

    fun onDestroy() {
        if (destroyed) return
        destroyed = true
        cancelPendingCheck()
    }

    private fun scheduleCheck(delayMs: Long) {
        pendingCheck?.let { scheduler.removeCallbacks(it) }
        val r = Runnable {
            pendingCheck = null
            if (destroyed || hooks.isInputViewVisible()) return@Runnable
            if (hooks.isCrdtSyncInFlight()) {
                scheduleCheck(CRDT_DEFER_POLL_MS)
                return@Runnable
            }
            hooks.tickRustIdleCutoff { closed ->
                if (destroyed || hooks.isInputViewVisible()) return@tickRustIdleCutoff
                if (closed) {
                    retryCount = 0
                    hooks.onIdleCutoffClosed()
                } else if (hooks.hasActivePeer() && retryCount < MAX_LATE_RETRIES) {
                    retryCount += 1
                    scheduleCheck(LATE_RETRY_DELAY_MS)
                }
            }
        }
        pendingCheck = r
        scheduler.postDelayed(delayMs, r)
    }

    companion object {
        const val IDLE_CUTOFF_DELAY_MS = 15_250L
        const val CRDT_DEFER_POLL_MS = 2_000L
        const val LATE_RETRY_DELAY_MS = 1_000L
        const val MAX_LATE_RETRIES = 2
    }
}
