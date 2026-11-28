package rs.carplay.receiver

import android.content.Context
import android.net.nsd.NsdManager
import android.net.nsd.NsdServiceInfo
import android.os.Build
import android.util.Log
import java.net.Inet6Address
import java.net.InetAddress
import java.util.concurrent.Executors

/**
 * Bonjour through Android's `NsdManager`: advertises `_airplay._tcp` with the TXT record Rust
 * builds, and browses for iPhones' `_carplay-ctrl._tcp` so Rust can invite them.
 */
class Bonjour(context: Context, private val onProblem: (String) -> Unit) {
    private val nsd = context.getSystemService(NsdManager::class.java)
    private val executor = Executors.newSingleThreadExecutor()
    private var registration: NsdManager.RegistrationListener? = null
    private var discovery: NsdManager.DiscoveryListener? = null

    /** Advertises the receiver. */
    fun advertise(name: String, port: Int, txt: List<Pair<String, String>>) {
        val nsd = nsd ?: return onProblem("Bonjour (NsdManager) is not available")
        unregister()
        val info = NsdServiceInfo().apply {
            serviceName = name
            serviceType = AIRPLAY
            this.port = port
            for ((key, value) in txt) setAttribute(key, value)
        }
        val listener = object : NsdManager.RegistrationListener {
            override fun onServiceRegistered(info: NsdServiceInfo) {
                Log.i(TAG, "advertising ${info.serviceName} ($AIRPLAY)")
            }

            override fun onRegistrationFailed(info: NsdServiceInfo, error: Int) {
                onProblem("Bonjour registration failed (error $error)")
            }

            override fun onServiceUnregistered(info: NsdServiceInfo) {}

            override fun onUnregistrationFailed(info: NsdServiceInfo, error: Int) {}
        }
        registration = listener
        try {
            nsd.registerService(info, NsdManager.PROTOCOL_DNS_SD, listener)
        } catch (e: RuntimeException) {
            registration = null
            onProblem("Bonjour registration failed: ${e.message}")
        }
    }

    /** Browses for iPhones; `found` gets one `ip:port` / `[ip%scope]:port` per line. */
    fun browse(scopeIndex: Int, found: (String) -> Unit) {
        val nsd = nsd ?: return
        val listener = object : NsdManager.DiscoveryListener {
            override fun onDiscoveryStarted(serviceType: String) {}

            override fun onDiscoveryStopped(serviceType: String) {}

            override fun onStartDiscoveryFailed(serviceType: String, errorCode: Int) {
                Log.w(TAG, "browse failed ($errorCode)")
            }

            override fun onStopDiscoveryFailed(serviceType: String, errorCode: Int) {}

            override fun onServiceLost(info: NsdServiceInfo) {}

            override fun onServiceFound(info: NsdServiceInfo) {
                resolve(nsd, info, scopeIndex, found)
            }
        }
        discovery = listener
        try {
            nsd.discoverServices(CARPLAY_CONTROL, NsdManager.PROTOCOL_DNS_SD, listener)
        } catch (e: RuntimeException) {
            discovery = null
            Log.w(TAG, "browse failed", e)
        }
    }

    @Suppress("DEPRECATION")
    private fun resolve(nsd: NsdManager, info: NsdServiceInfo, scopeIndex: Int, found: (String) -> Unit) {
        val listener = object : NsdManager.ResolveListener {
            override fun onResolveFailed(info: NsdServiceInfo, errorCode: Int) {
                Log.d(TAG, "resolve failed ($errorCode)")
            }

            override fun onServiceResolved(info: NsdServiceInfo) {
                val hosts: List<InetAddress> = if (Build.VERSION.SDK_INT >= 34) info.hostAddresses else listOfNotNull(info.host)
                val lines = hosts.map { format(it, info.port, scopeIndex) }
                if (lines.isNotEmpty()) executor.execute { found(lines.joinToString("\n")) }
            }
        }
        try {
            nsd.resolveService(info, listener)
        } catch (e: RuntimeException) {
            Log.d(TAG, "resolve failed", e)
        }
    }

    fun stop() {
        unregister()
        discovery?.let { runCatching { nsd?.stopServiceDiscovery(it) } }
        discovery = null
    }

    private fun unregister() {
        registration?.let { runCatching { nsd?.unregisterService(it) } }
        registration = null
    }

    companion object {
        private const val TAG = "carplay-bonjour"
        const val AIRPLAY = "_airplay._tcp"
        const val CARPLAY_CONTROL = "_carplay-ctrl._tcp"

        fun format(address: InetAddress, port: Int, scopeIndex: Int): String {
            val text = address.hostAddress!!.substringBefore('%')
            return if (address is Inet6Address) {
                val scope = if (address.scopeId != 0) address.scopeId else scopeIndex
                if (address.isLinkLocalAddress && scope != 0) "[$text%$scope]:$port" else "[$text]:$port"
            } else {
                "$text:$port"
            }
        }
    }
}
