package rs.carplay.receiver

import android.annotation.SuppressLint
import android.content.Context
import android.net.ConnectivityManager
import android.net.NetworkCapabilities
import android.net.wifi.WifiInfo
import android.net.wifi.WifiManager
import android.net.wifi.p2p.WifiP2pConfig
import android.net.wifi.p2p.WifiP2pGroup
import android.net.wifi.p2p.WifiP2pManager
import android.os.HandlerThread
import android.os.SystemClock
import android.util.Log
import java.net.Inet4Address
import java.net.Inet6Address
import java.net.NetworkInterface
import java.util.concurrent.CountDownLatch
import java.util.concurrent.TimeUnit
import java.util.concurrent.atomic.AtomicReference

/** The network the iPhone is sent to. */
data class WifiNetwork(
    val ssid: String,
    val passphrase: String,
    val channel: Int,
    val frequencyMhz: Int,
    val interfaceName: String,
    /** Addresses without scope: the IPv4 one first, then IPv6 link-local. */
    val addresses: List<String>,
    val interfaceIndex: Int,
    /** The group's MAC address, when Android reveals it. */
    val mac: String?,
    /** The home network (see [SharedNetwork]), not one of the app's. */
    val shared: Boolean = false,
    /** `wpa2Personal` or `wpa3Transition`, as 0x4301 states it. */
    val security: String = "wpa2Personal",
    /** `Wi-Fi` or `Ethernet`, for a shared network. */
    val transport: String? = null,
    /**
     * A shared network whose name or password is not known here: the iPhone is asked for
     * its network (the request for Rust, `shared.rs`), and [ssid] may be empty.
     */
    val askPhone: String? = null,
    /** Where a shared network's password came from (`shared.rs`); null while the iPhone is asked. */
    val passphraseFrom: String? = null,
)

/**
 * A Wi-Fi Direct group with a fixed name and passphrase, created with
 * `WifiP2pManager.createGroup(WifiP2pConfig)` (Android 10 and later). The iPhone joins it as a
 * plain WPA2 network ("legacy client"); Android runs DHCP for it. The group asks for the
 * 5 GHz band, with the group owner intent at maximum.
 */
class WifiDirect(private val context: Context) : WifiHost {
    private val manager = context.getSystemService(WifiP2pManager::class.java)
    private var thread: HandlerThread? = null
    private var channel: WifiP2pManager.Channel? = null

    class Failure(message: String) : WifiHost.Failure(message)

    /** Creates the group and waits for its interface and addresses. Call off the main thread. */
    override fun start(ssid: String, passphrase: String, timeoutMs: Long): WifiNetwork = create(ssid, passphrase, timeoutMs, null)

    /** Creates the group on one of these bands only, trying them in order (the device report's test). */
    fun start(ssid: String, passphrase: String, timeoutMs: Long, bands: List<Int>): WifiNetwork =
        create(ssid, passphrase, timeoutMs, bands)

    @SuppressLint("MissingPermission")
    private fun create(ssid: String, passphrase: String, timeoutMs: Long, bands: List<Int>?): WifiNetwork {
        val manager = manager ?: throw Failure("Wi-Fi Direct is not available on this device")
        val wifi = context.getSystemService(WifiManager::class.java)
        if (wifi != null && !wifi.isWifiEnabled) throw Failure("Wi-Fi is off; turn it on (the receiver's network needs it)")
        if (wifi != null && !wifi.isP2pSupported) throw Failure("Wi-Fi Direct is not supported on this device")
        val handlerThread = HandlerThread("wifi-direct").also { it.start() }
        thread = handlerThread
        val channel = manager.initialize(context, handlerThread.looper, null)
            ?: throw Failure("Wi-Fi Direct did not start (no channel)")
        this.channel = channel
        val deadline = SystemClock.elapsedRealtime() + timeoutMs

        // A group left over from an earlier run (or another app) would make createGroup fail.
        removeGroup(channel)

        // Where to put the group, best first. On the station's own 5 GHz channel the radio does
        // not have to switch channels between the two (multi-channel time sharing measured as
        // low as 49-281 kbit/s elsewhere); then any 5 GHz channel; then any band, which Apple
        // allows but does not recommend.
        val station = stationFrequency(context)
        val choices: List<Placement> = bands?.map { Placement.Band(it) } ?: buildList {
            if (station != null && station in 5160..5885) add(Placement.Frequency(station))
            add(Placement.Band(WifiP2pConfig.GROUP_OWNER_BAND_5GHZ))
            add(Placement.Band(WifiP2pConfig.GROUP_OWNER_BAND_AUTO))
        }
        var lastError: String? = null
        for (choice in choices) {
            val builder = WifiP2pConfig.Builder()
                .setNetworkName(ssid)
                .setPassphrase(passphrase)
            when (choice) {
                is Placement.Frequency -> builder.setGroupOperatingFrequency(choice.mhz)
                is Placement.Band -> builder.setGroupOperatingBand(choice.band)
            }
            val config = builder.build()
            if (android.os.Build.VERSION.SDK_INT >= 30) {
                config.groupOwnerIntent = WifiP2pConfig.GROUP_OWNER_INTENT_MAX
            }
            var error = call { listener -> manager.createGroup(channel, config, listener) }
            // Right after a group was removed (a restart, or a process that died with its group
            // up) Android answers BUSY for a moment.
            var busyRetries = 0
            while (error != null && error.startsWith("busy") && busyRetries < BUSY_RETRIES && SystemClock.elapsedRealtime() < deadline) {
                busyRetries++
                Log.i(TAG, "Wi-Fi Direct busy, trying again ($busyRetries)")
                SystemClock.sleep(BUSY_WAIT_MS)
                error = call { listener -> manager.createGroup(channel, config, listener) }
            }
            if (error == null) {
                lastError = null
                Log.i(TAG, "Wi-Fi Direct group requested: $choice (station at ${station ?: "none"} MHz)")
                break
            }
            Log.w(TAG, "Wi-Fi Direct group at $choice not created: $error")
            lastError = error
            if (error.startsWith("unsupported")) break
            // A failed request can leave a half-made group behind.
            removeGroup(channel)
        }
        lastError?.let { throw Failure("Wi-Fi Direct group not created: $it") }

        var group: WifiP2pGroup? = null
        while (SystemClock.elapsedRealtime() < deadline) {
            group = requestGroup(manager, channel)
            if (group != null && !group.`interface`.isNullOrEmpty() && group.frequency > 0) break
            SystemClock.sleep(300)
        }
        val g = group ?: throw Failure("Wi-Fi Direct group did not come up")
        val iface = g.`interface` ?: throw Failure("Wi-Fi Direct group has no interface")
        val channelNumber = frequencyToChannel(g.frequency)
            ?: throw Failure("Wi-Fi Direct group on an unknown frequency (${g.frequency} MHz)")

        val found = waitForAddresses(iface, deadline)
        val addresses = found.addresses
        val index = found.index
        var mac = found.mac
        if (addresses.isEmpty()) throw Failure("Wi-Fi Direct interface $iface has no address")
        if (mac == null) {
            mac = g.owner?.deviceAddress?.uppercase()?.takeIf { it != "02:00:00:00:00:00" }
        }
        return WifiNetwork(
            ssid = g.networkName ?: ssid,
            passphrase = g.passphrase ?: passphrase,
            channel = channelNumber,
            frequencyMhz = g.frequency,
            interfaceName = iface,
            addresses = addresses,
            interfaceIndex = index,
            mac = mac,
        )
    }

    override fun stop() {
        val manager = manager
        val channel = channel
        if (manager != null && channel != null) {
            removeGroup(channel)
            channel.close()
        }
        this.channel = null
        thread?.quitSafely()
        thread = null
    }

    private sealed interface Placement {
        data class Frequency(val mhz: Int) : Placement {
            override fun toString() = "$mhz MHz (the station's)"
        }

        data class Band(val band: Int) : Placement {
            override fun toString() = when (band) {
                WifiP2pConfig.GROUP_OWNER_BAND_5GHZ -> "5 GHz band"
                WifiP2pConfig.GROUP_OWNER_BAND_2GHZ -> "2.4 GHz band"
                else -> "any band"
            }
        }
    }

    private fun removeGroup(channel: WifiP2pManager.Channel) {
        manager?.let { m -> call { listener -> m.removeGroup(channel, listener) } }
    }

    @SuppressLint("MissingPermission")
    private fun requestGroup(manager: WifiP2pManager, channel: WifiP2pManager.Channel): WifiP2pGroup? {
        val result = AtomicReference<WifiP2pGroup?>()
        val latch = CountDownLatch(1)
        manager.requestGroupInfo(channel) {
            result.set(it)
            latch.countDown()
        }
        latch.await(3, TimeUnit.SECONDS)
        return result.get()
    }

    /** Runs an action with a listener and waits for it: null on success, else the reason. */
    private fun call(action: (WifiP2pManager.ActionListener) -> Unit): String? {
        val result = AtomicReference<String?>("no answer from Wi-Fi Direct")
        val latch = CountDownLatch(1)
        try {
            action(object : WifiP2pManager.ActionListener {
                override fun onSuccess() {
                    result.set(null)
                    latch.countDown()
                }

                override fun onFailure(reason: Int) {
                    result.set(reasonText(reason))
                    latch.countDown()
                }
            })
        } catch (e: SecurityException) {
            return "permission denied (${e.message})"
        }
        latch.await(10, TimeUnit.SECONDS)
        return result.get()
    }

    companion object {
        private const val TAG = "carplay-wifi"
        private const val BUSY_RETRIES = 5
        private const val BUSY_WAIT_MS = 1_000L

        fun reasonText(reason: Int): String = when (reason) {
            WifiP2pManager.P2P_UNSUPPORTED -> "unsupported on this device"
            WifiP2pManager.BUSY -> "busy (another Wi-Fi Direct connection or group is active)"
            WifiP2pManager.NO_SERVICE_REQUESTS -> "no service requests"
            WifiP2pManager.ERROR -> "internal error"
            else -> "error $reason"
        }

        /** The frequency this device's own Wi-Fi connection is on, if it is connected. */
        fun stationFrequency(context: Context): Int? {
            val connectivity = context.getSystemService(ConnectivityManager::class.java)
            if (connectivity != null && android.os.Build.VERSION.SDK_INT >= 31) {
                @Suppress("DEPRECATION") // allNetworks: the active network may be cellular.
                for (network in connectivity.allNetworks) {
                    val caps = connectivity.getNetworkCapabilities(network) ?: continue
                    if (!caps.hasTransport(NetworkCapabilities.TRANSPORT_WIFI)) continue
                    val info = caps.transportInfo as? WifiInfo ?: continue
                    if (info.frequency > 0) return info.frequency
                }
                return null
            }
            @Suppress("DEPRECATION") // The only way before Android 12; frequency is not redacted.
            val info = context.getSystemService(WifiManager::class.java)?.connectionInfo
            return info?.frequency?.takeIf { it > 0 && info.networkId != -1 }
        }

        /** An interface's addresses (IPv4 first, then IPv6 link-local, without scope). */
        data class Found(val addresses: List<String>, val index: Int, val mac: String?)

        /**
         * Waits until `iface` has an IPv4 and an IPv6 link-local address (the latter comes after
         * duplicate address detection), or the deadline passes; returns what it has then.
         */
        fun waitForAddresses(iface: String, deadline: Long): Found {
            var found = Found(emptyList(), 0, null)
            while (SystemClock.elapsedRealtime() < deadline) {
                val nif = runCatching { NetworkInterface.getByName(iface) }.getOrNull()
                if (nif != null) {
                    val mac = runCatching { nif.hardwareAddress }.getOrNull()
                        ?.joinToString(":") { "%02X".format(it.toInt() and 0xFF) }
                    val all = nif.inetAddresses.toList()
                    val v4 = all.filterIsInstance<Inet4Address>().mapNotNull { it.hostAddress }
                    val v6 = all.filterIsInstance<Inet6Address>().filter { it.isLinkLocalAddress }
                        .mapNotNull { it.hostAddress?.substringBefore('%') }
                    found = Found(v4 + v6, nif.index, mac)
                    if (v4.isNotEmpty() && v6.isNotEmpty()) break
                }
                SystemClock.sleep(250)
            }
            return found
        }

        /** IEEE 802.11 channel number for a frequency in MHz. */
        fun frequencyToChannel(mhz: Int): Int? = when {
            mhz in 2412..2472 -> (mhz - 2407) / 5
            mhz == 2484 -> 14
            mhz in 5160..5885 -> (mhz - 5000) / 5
            mhz in 5955..7115 -> (mhz - 5950) / 5
            else -> null
        }
    }
}
