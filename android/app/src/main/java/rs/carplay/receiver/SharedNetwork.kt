package rs.carplay.receiver

import android.content.Context
import android.net.ConnectivityManager
import android.net.Network
import android.net.NetworkCapabilities
import android.net.wifi.WifiInfo
import android.net.wifi.WifiManager
import android.os.Build
import android.os.SystemClock
import android.util.Log
import org.json.JSONArray
import org.json.JSONObject
import java.net.Inet4Address
import java.net.Inet6Address
import java.net.NetworkInterface

/**
 * Shared-network mode, the default on TVs: the app creates no
 * network. The iPhone is sent to the home network this device is already on, over Wi-Fi or
 * Ethernet, and both must be on it. Android shows the interface and its addresses; on Wi-Fi
 * also the channel, the security (Android 12 and later) and, with location access, the name.
 * What Android does not show (the password always, the name on Ethernet) the receiver asks the
 * iPhone for over Bluetooth (iOS asks its user first); if the iPhone does not share it, the app
 * asks the user once, with Skip trying without the password. Which network to hand the
 * iPhone, or why this one cannot be used (open, WEP, WPA3 only, Enterprise), Rust decides with
 * the Linux receiver's rules (`shared.rs`, `carplay_iap2::shared_network`).
 */
class SharedNetwork(private val context: Context) : WifiHost {
    /** What Android shows of the network this device is on. */
    data class Seen(
        val transport: String,
        val interfaceName: String,
        val interfaceIndex: Int,
        /** Without scope, IPv4 first. */
        val addresses: List<String>,
        /** The Wi-Fi network's name, if Android shows it. */
        val ssid: String?,
        val frequencyMhz: Int,
        /** `WifiInfo.getCurrentSecurityType()`, -1 when unknown. */
        val securityType: Int,
    )

    /** `ssid` and `passphrase` are the settings (empty: not set). */
    override fun start(ssid: String, passphrase: String, timeoutMs: Long): WifiNetwork {
        val deadline = SystemClock.elapsedRealtime() + timeoutMs
        var seen = look(context)
        // Just after boot the network may not be up yet.
        while ((seen == null || seen.addresses.none { !it.contains(':') }) && SystemClock.elapsedRealtime() < deadline) {
            SystemClock.sleep(500)
            seen = look(context)
        }
        val s = seen ?: throw WifiHost.Failure("This device is not on a Wi-Fi or Ethernet network")
        val settings = Settings.load(context)
        val applies = savedPasswordApplies(settings.homeWifiPassphraseSsid, ssid.ifEmpty { s.ssid })
        val pass = if (applies) passphrase else ""
        val skipped = applies && pass.isEmpty() && settings.homeWifiPassphraseSkipped
        val request = request(s, ssid, pass, skipped)
        val result = JSONObject(Native.sharedNetwork(request.toString()))
        result.optString("error").takeIf { it.isNotEmpty() }?.let { throw WifiHost.Failure(it) }
        val addresses = result.getJSONArray("addresses").let { list -> (0 until list.length()).map { list.getString(it) } }
        val askPhone = result.optBoolean("askPhone")
        val ssidFrom = result.optString("ssidFrom").ifEmpty { null }
        val passphraseFrom = when {
            askPhone && pass.isEmpty() -> null
            pass.isNotEmpty() -> "settings"
            else -> result.optString("passphraseFrom").ifEmpty { null }
        }
        DeviceReport.noteShared(context, "${describe(ssidFrom, passphraseFrom)}, ${s.transport}")
        Log.i(
            TAG,
            "shared network ${result.getString("ssid").ifEmpty { "(name from the iPhone)" }} on ${s.interfaceName} " +
                "(${s.transport}), channel ${result.getInt("channel")}${if (askPhone) ", asking the iPhone" else ""}",
        )
        return WifiNetwork(
            ssid = result.getString("ssid"),
            passphrase = result.getString("passphrase"),
            channel = result.getInt("channel"),
            frequencyMhz = s.frequencyMhz,
            interfaceName = s.interfaceName,
            addresses = addresses,
            interfaceIndex = s.interfaceIndex,
            mac = null,
            shared = true,
            security = result.getString("security"),
            transport = s.transport,
            askPhone = if (askPhone) request.toString() else null,
            passphraseFrom = passphraseFrom,
        )
    }

    override fun stop() {}

    /** What to ask before starting: the password (once), and the name where Android hides it. */
    data class Ask(val name: Boolean, val password: Boolean, val knownName: String?, val ethernet: Boolean)

    companion object {
        private const val TAG = "carplay-wifi"

        /**
         * What the user must be asked before the receiver starts in home-network mode, or null.
         * No password is asked for a network the receiver refuses whatever the password (open,
         * WEP, Enterprise: Rust decides, as on Linux); Start then shows why.
         */
        fun ask(context: Context): Ask? {
            val settings = Settings.load(context)
            if (settings.wifiMode != Settings.WIFI_SHARED) return null
            val seen = look(context)
            val name = settings.homeWifiName.isEmpty() && seen?.ssid == null
            val refused = !name && seen != null &&
                JSONObject(Native.sharedNetwork(request(seen, settings.homeWifiName, "", skipped = true).toString()))
                    .optString("error").isNotEmpty()
            val known = savedPasswordApplies(settings.homeWifiPassphraseSsid, settings.homeWifiName.ifEmpty { seen?.ssid }) &&
                (settings.homeWifiPassphrase.isNotEmpty() || settings.homeWifiPassphraseSkipped)
            val password = !known && !refused
            if (!name && !password) return null
            return Ask(name, password, settings.homeWifiName.ifEmpty { seen?.ssid }, ethernet = seen?.transport == "Ethernet")
        }

        /**
         * Whether the saved password (or Skip), kept for `savedFor` (empty: any), belongs to
         * `network`, the name in use (typed, or Android's; null or empty: not known). One kept for
         * another network does not apply, and the iPhone is asked again.
         */
        fun savedPasswordApplies(savedFor: String, network: String?): Boolean =
            savedFor.isEmpty() || network.isNullOrEmpty() || savedFor == network

        /** For the device report: where the name and the password came from (null: asked of the iPhone). */
        fun describe(ssidFrom: String?, passphraseFrom: String?): String =
            "name ${source(ssidFrom)}, password ${source(passphraseFrom)}"

        /** `shared.rs` origins in words. */
        fun source(from: String?): String = when (from) {
            null -> "asked of the iPhone"
            "host" -> "from Android (WifiInfo)"
            "settings" -> "typed"
            "device" -> "from the iPhone"
            "unknown" -> "skipped (sent empty)"
            else -> from
        }

        /**
         * The request for `shared.rs`: `ssid` and `passphrase` are the settings (empty: not
         * set), `skipped` that the user chose to try without the password.
         */
        private fun request(s: Seen, ssid: String, passphrase: String, skipped: Boolean): JSONObject {
            val channel = WifiDirect.frequencyToChannel(s.frequencyMhz)?.takeIf { s.frequencyMhz < 5925 }
            val request = JSONObject()
                .put("addresses", JSONArray(s.addresses))
                .apply {
                    s.ssid?.let { put("hostSsid", it) }
                    channel?.let { put("hostChannel", it) }
                    // 6 GHz needs WPA3, which says nothing about the same network on 2.4 and 5 GHz.
                    if (s.frequencyMhz < 5925) put("hostSecurity", s.securityType)
                    if (ssid.isNotEmpty()) put("ssid", ssid)
                    if (passphrase.isNotEmpty()) put("passphrase", passphrase)
                    put("passphraseSkipped", skipped)
                    put("transport", s.transport)
                }
            return request
        }

        /**
         * On an Android TV over Wi-Fi whose name Android hides: location access lets the app read
         * it (one system dialog instead of typing). Not on Fire TV, where Amazon advises apps not
         * to use location; the name is asked there instead.
         */
        fun locationShowsName(context: Context): Boolean {
            val settings = Settings.load(context)
            if (settings.wifiMode != Settings.WIFI_SHARED || settings.homeWifiName.isNotEmpty()) return false
            if (!Tv.isTv(context) || Tv.isFireTv(context)) return false
            val seen = look(context) ?: return false
            return seen.transport == "Wi-Fi" && seen.ssid == null
        }

        /** The Wi-Fi or Ethernet network this device is on, or null. */
        fun look(context: Context): Seen? {
            val connectivity = context.getSystemService(ConnectivityManager::class.java) ?: return null
            @Suppress("DEPRECATION") // allNetworks: the default network may be a VPN or cellular.
            val candidates = listOfNotNull(connectivity.activeNetwork) + connectivity.allNetworks.toList()
            for (network in candidates.distinct()) {
                val caps = connectivity.getNetworkCapabilities(network) ?: continue
                if (caps.hasTransport(NetworkCapabilities.TRANSPORT_VPN)) continue
                val transport = when {
                    caps.hasTransport(NetworkCapabilities.TRANSPORT_ETHERNET) -> "Ethernet"
                    caps.hasTransport(NetworkCapabilities.TRANSPORT_WIFI) -> "Wi-Fi"
                    else -> continue
                }
                return seen(context, connectivity, network, caps, transport) ?: continue
            }
            return null
        }

        private fun seen(
            context: Context,
            connectivity: ConnectivityManager,
            network: Network,
            caps: NetworkCapabilities,
            transport: String,
        ): Seen? {
            val link = connectivity.getLinkProperties(network) ?: return null
            val name = link.interfaceName ?: return null
            val all = link.linkAddresses.map { it.address }
            val v4 = all.filterIsInstance<Inet4Address>().mapNotNull { it.hostAddress }
            val v6 = all.filterIsInstance<Inet6Address>().filter { it.isLinkLocalAddress }
                .mapNotNull { it.hostAddress?.substringBefore('%') }
            val index = runCatching { NetworkInterface.getByName(name)?.index }.getOrNull() ?: 0
            val wifi = if (transport == "Wi-Fi") wifiInfo(context, caps) else null
            return Seen(
                transport = transport,
                interfaceName = name,
                interfaceIndex = index,
                addresses = v4 + v6,
                ssid = wifi?.let { ssid(it) ?: connectionSsid(context) },
                frequencyMhz = wifi?.frequency?.takeIf { it > 0 } ?: 0,
                securityType = if (wifi != null && Build.VERSION.SDK_INT >= 31) wifi.currentSecurityType else -1,
            )
        }

        private fun wifiInfo(context: Context, caps: NetworkCapabilities): WifiInfo? {
            if (Build.VERSION.SDK_INT >= 31) return caps.transportInfo as? WifiInfo
            @Suppress("DEPRECATION") // The only way before Android 12.
            return context.getSystemService(WifiManager::class.java)?.connectionInfo
        }

        /**
         * The name from `WifiManager.getConnectionInfo()`. From Android 12 the `WifiInfo` in
         * `getNetworkCapabilities()` never carries the name (only a network callback registered
         * with location info does); this deprecated call still does, with location access.
         */
        @Suppress("DEPRECATION")
        private fun connectionSsid(context: Context): String? =
            context.getSystemService(WifiManager::class.java)?.connectionInfo?.let { ssid(it) }

        /** The name, when Android shows it (quoted); without location access it shows `<unknown ssid>`. */
        @Suppress("DEPRECATION") // WifiInfo.getSSID: getWifiSsid is API 33.
        private fun ssid(info: WifiInfo): String? {
            val raw = info.ssid ?: return null
            return if (raw.length >= 2 && raw.startsWith('"') && raw.endsWith('"')) raw.substring(1, raw.length - 1) else null
        }

        /** Android's security type names, for the device report. */
        fun securityName(type: Int): String = when (type) {
            -1 -> "unknown"
            0 -> "open"
            1 -> "WEP"
            2 -> "WPA2 Personal (PSK)"
            3 -> "Enterprise (EAP)"
            4 -> "WPA3 Personal (SAE)"
            5 -> "WPA3 Enterprise 192-bit"
            6 -> "Enhanced Open (OWE)"
            else -> "type $type"
        }
    }
}
