package rs.carplay.receiver

import android.annotation.SuppressLint
import android.content.Context
import android.net.wifi.SoftApConfiguration
import android.net.wifi.WifiManager
import android.net.wifi.WifiSsid
import android.os.Build
import android.os.SystemClock
import android.util.Log
import android.util.SparseIntArray
import java.net.Inet4Address
import java.net.NetworkInterface
import java.util.concurrent.CountDownLatch
import java.util.concurrent.Executor
import java.util.concurrent.TimeUnit
import java.util.concurrent.atomic.AtomicReference

/**
 * A local-only hotspot with our own name and passphrase (WPA2), started with
 * `WifiManager.startLocalOnlyHotspotWithConfiguration` (API 36.1 and later: earlier releases
 * cannot set the name and passphrase). Unlike a Wi-Fi Direct group the name needs no `DIRECT-`
 * prefix. Not tried with an iPhone yet.
 *
 * Android does not tell a normal app which channel the hotspot ended up on or which interface
 * it uses. The app asks for one 5 GHz channel (the station's, so the radio need not switch
 * channels, else 36) and reports that channel to the iPhone; the interface is the one that
 * gains an IPv4 address once the hotspot is up.
 */
class LocalHotspot(private val context: Context) : WifiHost {
    private var reservation: WifiManager.LocalOnlyHotspotReservation? = null

    /**
     * Runs Android's answer on the binder thread it arrives on: an answer that comes after the
     * start gave up, even after [stop], still reaches the callback, which closes it.
     */
    private val callbacks = Executor { it.run() }

    @SuppressLint("MissingPermission")
    override fun start(ssid: String, passphrase: String, timeoutMs: Long): WifiNetwork {
        if (!supported) throw WifiHost.Failure(NEEDS_API)
        val wifi = context.getSystemService(WifiManager::class.java)
            ?: throw WifiHost.Failure("Wi-Fi is not available on this device")
        if (!wifi.isWifiEnabled) throw WifiHost.Failure("Wi-Fi is off; turn it on (the receiver's network needs it)")
        val deadline = SystemClock.elapsedRealtime() + timeoutMs
        val before = ipv4Interfaces()
        val station = WifiDirect.stationFrequency(context)
        val channel = station?.takeIf { it in 5160..5885 }?.let { WifiDirect.frequencyToChannel(it) } ?: DEFAULT_CHANNEL
        val reserved = startHotspot(wifi, ssid, passphrase, channel)
        reservation = reserved

        // The interface: the first one with an IPv4 address that did not have one before.
        var iface: String? = null
        while (iface == null && SystemClock.elapsedRealtime() < deadline) {
            iface = (ipv4Interfaces() - before).firstOrNull { !it.startsWith("p2p") }
            if (iface == null) SystemClock.sleep(250)
        }
        if (iface == null) throw WifiHost.Failure("The hotspot started but its interface was not found")
        val found = WifiDirect.waitForAddresses(iface, deadline)
        if (found.addresses.isEmpty()) throw WifiHost.Failure("Hotspot interface $iface has no address")
        val config = reserved.softApConfiguration
        Log.i(TAG, "local-only hotspot on $iface, asked for channel $channel: $config")
        return WifiNetwork(
            ssid = config.wifiSsid?.toString()?.removeSurrounding("\"") ?: ssid,
            passphrase = config.passphrase ?: passphrase,
            channel = channel,
            frequencyMhz = channelToFrequency(channel),
            interfaceName = iface,
            addresses = found.addresses,
            interfaceIndex = found.index,
            mac = found.mac,
        )
    }

    private fun startHotspot(wifi: WifiManager, ssid: String, passphrase: String, channel: Int): WifiManager.LocalOnlyHotspotReservation {
        if (Build.VERSION.SDK_INT_FULL < Build.VERSION_CODES_FULL.BAKLAVA_1) throw WifiHost.Failure(NEEDS_API)
        val config = SoftApConfiguration.Builder()
            .setWifiSsid(WifiSsid.fromBytes(ssid.toByteArray()))
            .setPassphrase(passphrase, SoftApConfiguration.SECURITY_TYPE_WPA2_PSK)
            .setChannels(SparseIntArray().apply { put(SoftApConfiguration.BAND_5GHZ, channel) })
            .build()
        val result = AtomicReference<Any>(NO_ANSWER)
        val latch = CountDownLatch(1)
        try {
            wifi.startLocalOnlyHotspotWithConfiguration(config, callbacks, object : WifiManager.LocalOnlyHotspotCallback() {
                override fun onStarted(reservation: WifiManager.LocalOnlyHotspotReservation) {
                    // Too late: the start gave up waiting, so nothing else would close it and
                    // the hotspot would stay up as long as the app runs.
                    if (result.getAndSet(reservation) === GAVE_UP) reservation.close()
                    latch.countDown()
                }

                override fun onFailed(reason: Int) {
                    result.compareAndSet(NO_ANSWER, reasonText(reason))
                    latch.countDown()
                }

                override fun onStopped() {
                    Log.w(TAG, "local-only hotspot stopped by the system")
                }
            })
        } catch (e: SecurityException) {
            throw WifiHost.Failure("Hotspot not permitted: ${e.message}")
        } catch (e: IllegalArgumentException) {
            throw WifiHost.Failure("Hotspot settings refused: ${e.message}")
        }
        latch.await(15, TimeUnit.SECONDS)
        return when (val r = result.getAndSet(GAVE_UP)) {
            is WifiManager.LocalOnlyHotspotReservation -> r
            else -> throw WifiHost.Failure("Hotspot not started: $r")
        }
    }

    override fun stop() {
        runCatching { reservation?.close() }
        reservation = null
    }

    companion object {
        private const val TAG = "carplay-wifi"
        private const val NEEDS_API = "A hotspot with a chosen name needs API 36.1 or later"

        /** What the start's answer is before Android gives one, and once the start stopped waiting. */
        private const val NO_ANSWER = "no answer from Wi-Fi"
        private val GAVE_UP = Any()

        /** Channel 36: 5 GHz, allowed for an access point in most countries, not DFS. */
        private const val DEFAULT_CHANNEL = 36

        /** Whether this Android can start a hotspot with a chosen name and passphrase. */
        val supported: Boolean
            get() = Build.VERSION.SDK_INT >= 36 && Build.VERSION.SDK_INT_FULL >= Build.VERSION_CODES_FULL.BAKLAVA_1

        fun reasonText(reason: Int): String = when (reason) {
            WifiManager.LocalOnlyHotspotCallback.ERROR_NO_CHANNEL -> "no channel available"
            WifiManager.LocalOnlyHotspotCallback.ERROR_INCOMPATIBLE_MODE -> "Wi-Fi is in a mode that does not allow it (tethering on?)"
            WifiManager.LocalOnlyHotspotCallback.ERROR_TETHERING_DISALLOWED -> "tethering is not allowed on this device"
            else -> "error $reason"
        }

        private fun channelToFrequency(channel: Int): Int = if (channel <= 14) 2407 + channel * 5 else 5000 + channel * 5

        private fun ipv4Interfaces(): Set<String> = runCatching {
            NetworkInterface.getNetworkInterfaces().toList()
                .filter { nif -> nif.isUp && !nif.isLoopback && nif.inetAddresses.toList().any { it is Inet4Address } }
                .map { it.name }
                .toSet()
        }.getOrDefault(emptySet())
    }
}
