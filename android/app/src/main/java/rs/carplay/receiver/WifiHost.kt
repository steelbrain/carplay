package rs.carplay.receiver

import android.content.Context

/** Creates the Wi-Fi network the iPhone joins (or finds the shared one), and takes it down. */
interface WifiHost {
    /** Why the network could not be created, in words for the user. */
    open class Failure(message: String) : Exception(message)

    /** Creates the network and waits for its interface and addresses. Call off the main thread. */
    fun start(ssid: String, passphrase: String, timeoutMs: Long = 20_000): WifiNetwork

    fun stop()

    companion object {
        /** The host for a `Settings.wifiMode` value. */
        fun forMode(context: Context, mode: String): WifiHost = when {
            mode == Settings.WIFI_SHARED -> SharedNetwork(context)
            mode == Settings.WIFI_HOTSPOT && LocalHotspot.supported -> LocalHotspot(context)
            else -> WifiDirect(context)
        }
    }
}
