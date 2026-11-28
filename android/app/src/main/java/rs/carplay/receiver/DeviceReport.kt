package rs.carplay.receiver

import android.Manifest
import android.annotation.SuppressLint
import android.bluetooth.BluetoothManager
import android.content.Context
import android.content.pm.PackageManager
import android.hardware.display.DisplayManager
import android.media.AudioDeviceInfo
import android.media.AudioManager
import android.media.MediaCodecInfo
import android.media.MediaCodecList
import android.media.MediaFormat
import android.net.wifi.WifiManager
import android.net.wifi.p2p.WifiP2pConfig
import android.os.Build
import android.os.SystemClock
import android.view.Display
import androidx.core.content.ContextCompat
import androidx.core.content.edit
import java.io.File
import java.text.SimpleDateFormat
import java.util.Date
import java.util.Locale

/**
 * The "device report": what this device offers a CarPlay receiver, for TVs and head units
 * alike. Collected on demand, shown on its own screen and
 * saved as a text file. The Wi-Fi Direct test creates and removes groups, so it runs only
 * on request while the receiver is stopped.
 */
object DeviceReport {
    data class Section(val title: String, val rows: List<Pair<String, String>>)

    private const val PREFS = "report"

    /** Everything that can be read without changing anything. */
    fun collect(context: Context): List<Section> = listOf(
        device(context),
        network(context),
        sharedNetwork(context),
        wifiDirect(context),
        decoders(),
        audio(context),
        bluetooth(context),
        display(context),
    )

    private fun device(context: Context) = Section(
        "Device",
        listOf(
            "Model" to "${Build.MANUFACTURER} ${Build.MODEL} (${Build.DEVICE})",
            "Android" to "${Build.VERSION.RELEASE} (API ${Build.VERSION.SDK_INT})",
            "Build" to Build.DISPLAY,
            "ABIs" to Build.SUPPORTED_ABIS.joinToString(", "),
            "TV (leanback)" to yesNo(Tv.isTv(context)),
            "Fire TV" to yesNo(Tv.isFireTv(context)),
            "Touchscreen" to yesNo(context.packageManager.hasSystemFeature(PackageManager.FEATURE_TOUCHSCREEN)),
            "Low-RAM device" to yesNo(context.getSystemService(android.app.ActivityManager::class.java)?.isLowRamDevice == true),
        ),
    )

    private fun network(context: Context): Section {
        val seen = SharedNetwork.look(context)
        val rows = mutableListOf<Pair<String, String>>()
        if (seen == null) {
            rows += "Network" to "not on Wi-Fi or Ethernet"
        } else {
            rows += "Network" to "${seen.transport} on ${seen.interfaceName}"
            rows += "Addresses" to seen.addresses.joinToString(", ").ifEmpty { "none" }
            if (seen.transport == "Wi-Fi") {
                rows += "Wi-Fi name" to (seen.ssid ?: "hidden by Android (needs location access)")
                rows += "Frequency" to if (seen.frequencyMhz > 0) "${seen.frequencyMhz} MHz" else "unknown"
                rows += "Security" to if (Build.VERSION.SDK_INT >= 31) SharedNetwork.securityName(seen.securityType) else "unknown before Android 12"
            }
        }
        val wifi = context.getSystemService(WifiManager::class.java)
        rows += "Wi-Fi" to when {
            wifi == null -> "none"
            !wifi.isWifiEnabled -> "off"
            else -> "on" + if (wifi.is5GHzBandSupported) ", 5 GHz" else ", 2.4 GHz only"
        }
        if (wifi != null && Build.VERSION.SDK_INT >= 30) {
            rows += "Station + access point at once" to yesNo(wifi.isStaApConcurrencySupported)
        }
        return Section("Network", rows)
    }

    /**
     * How the home network was handed to the iPhone and whether it then connected: the hardware
     * test that settles whether the iPhone needs the right password when it is already on the
     * network.
     */
    private fun sharedNetwork(context: Context): Section {
        val prefs = context.getSharedPreferences(PREFS, Context.MODE_PRIVATE)
        return Section(
            "Home network mode",
            listOf(
                "Last start" to (prefs.getString("sharedSetup", null) ?: "not used yet"),
                "Asking the iPhone" to (prefs.getString("phoneWifi", null) ?: "not asked yet"),
                "Last iPhone" to (prefs.getString("sharedResult", null) ?: "none yet"),
            ),
        )
    }

    /** How the last start in home-network mode found the network's name and password. */
    fun noteShared(context: Context, text: String) {
        context.getSharedPreferences(PREFS, Context.MODE_PRIVATE).edit { putString("sharedSetup", "$text, ${now()}") }
    }

    /** What came of asking the iPhone for its Wi-Fi network (0x5700). */
    fun notePhoneWifi(context: Context, text: String) {
        context.getSharedPreferences(PREFS, Context.MODE_PRIVATE).edit { putString("phoneWifi", "$text, ${now()}") }
    }

    /** Whether the iPhone sent to the home network connected. */
    fun noteSharedResult(context: Context, text: String) {
        context.getSharedPreferences(PREFS, Context.MODE_PRIVATE).edit { putString("sharedResult", "$text, ${now()}") }
    }

    private fun wifiDirect(context: Context): Section {
        val rows = mutableListOf<Pair<String, String>>()
        rows += "Wi-Fi Direct feature" to yesNo(context.packageManager.hasSystemFeature(PackageManager.FEATURE_WIFI_DIRECT))
        val prefs = context.getSharedPreferences(PREFS, Context.MODE_PRIVATE)
        rows += "Group test" to (prefs.getString("wifiDirectTest", null) ?: "not run (Test Wi-Fi Direct, with the receiver stopped)")
        return Section("Wi-Fi Direct", rows)
    }

    private fun decoders(): Section {
        val rows = mutableListOf<Pair<String, String>>()
        val codecs = MediaCodecList(MediaCodecList.REGULAR_CODECS).codecInfos.filter { !it.isEncoder }
        for (mime in listOf(MediaFormat.MIMETYPE_VIDEO_AVC, MediaFormat.MIMETYPE_VIDEO_HEVC)) {
            val found = codecs.filter { info -> info.supportedTypes.any { it.equals(mime, ignoreCase = true) } }
            if (found.isEmpty()) rows += mime to "none"
            for (info in found) rows += mime to decoderText(info, mime)
        }
        return Section("Video decoders", rows)
    }

    private fun decoderText(info: MediaCodecInfo, mime: String): String {
        val caps = runCatching { info.getCapabilitiesForType(mime) }.getOrNull()
        val parts = mutableListOf(info.name)
        parts += if (info.isHardwareAccelerated) "hardware" else "software"
        if (caps != null && Build.VERSION.SDK_INT >= 30) {
            parts += "low latency " + yesNo(caps.isFeatureSupported(MediaCodecInfo.CodecCapabilities.FEATURE_LowLatency))
        }
        caps?.videoCapabilities?.let { parts += "up to ${it.supportedWidths.upper}x${it.supportedHeights.upper}" }
        DecoderQuirks.lowLatency(info.name, mime).describe()?.let { parts += "receiver sets $it" }
        return parts.joinToString(", ")
    }

    private fun audio(context: Context): Section {
        val rows = mutableListOf<Pair<String, String>>()
        rows += "Microphone feature" to yesNo(Tv.hasMicrophone(context))
        val granted = ContextCompat.checkSelfPermission(context, Manifest.permission.RECORD_AUDIO) == PackageManager.PERMISSION_GRANTED
        rows += "Microphone permission" to if (granted) "granted" else "not granted"
        rows += "Microphone asked for" to if (Settings.asksForMicrophone(context)) "yes" else "no (the iPhone gets silence)"
        val manager = context.getSystemService(AudioManager::class.java)
        val inputs = manager?.getDevices(AudioManager.GET_DEVICES_INPUTS).orEmpty()
        rows += "Inputs" to inputs.joinToString(", ") { "${typeName(it.type)} ${it.productName}".trim() }.ifEmpty { "none" }
        manager?.getProperty(AudioManager.PROPERTY_OUTPUT_FRAMES_PER_BUFFER)?.let { frames ->
            rows += "Output" to "$frames frames per buffer at ${manager.getProperty(AudioManager.PROPERTY_OUTPUT_SAMPLE_RATE)} Hz"
        }
        return Section("Audio", rows)
    }

    private fun typeName(type: Int): String = when (type) {
        AudioDeviceInfo.TYPE_BUILTIN_MIC -> "built-in microphone"
        AudioDeviceInfo.TYPE_USB_DEVICE, AudioDeviceInfo.TYPE_USB_HEADSET -> "USB"
        AudioDeviceInfo.TYPE_BLUETOOTH_SCO -> "Bluetooth"
        AudioDeviceInfo.TYPE_WIRED_HEADSET -> "headset"
        AudioDeviceInfo.TYPE_TELEPHONY -> "telephony"
        AudioDeviceInfo.TYPE_REMOTE_SUBMIX -> "remote submix"
        else -> "type $type"
    }

    @SuppressLint("MissingPermission") // Checked first.
    private fun bluetooth(context: Context): Section {
        val rows = mutableListOf<Pair<String, String>>()
        val adapter = context.getSystemService(BluetoothManager::class.java)?.adapter
        rows += "Bluetooth" to when {
            adapter == null -> "none"
            !adapter.isEnabled -> "off"
            else -> "on"
        }
        val prefs = context.getSharedPreferences(PREFS, Context.MODE_PRIVATE)
        rows += "Make visible (Android's dialog)" to (prefs.getString("discoverable", null) ?: "not tried (Pair a new iPhone, Make visible)")
        val connect = Build.VERSION.SDK_INT < 31 ||
            ContextCompat.checkSelfPermission(context, Manifest.permission.BLUETOOTH_CONNECT) == PackageManager.PERMISSION_GRANTED
        if (adapter != null && connect) {
            val bonded = runCatching { adapter.bondedDevices.orEmpty() }.getOrDefault(emptySet())
            rows += "Paired devices" to bonded.joinToString(", ") { it.name ?: it.address }.ifEmpty { "none" }
        }
        return Section("Bluetooth", rows)
    }

    private fun display(context: Context): Section {
        val rows = mutableListOf<Pair<String, String>>()
        val display = context.getSystemService(DisplayManager::class.java)?.getDisplay(Display.DEFAULT_DISPLAY)
        if (display != null) {
            val mode = display.mode
            rows += "Mode" to "${mode.physicalWidth}x${mode.physicalHeight} at ${"%.0f".format(mode.refreshRate)} Hz"
            if (Build.VERSION.SDK_INT >= 30) rows += "Low-latency picture (ALLM)" to yesNo(display.isMinimalPostProcessingSupported)
        }
        val metrics = context.resources.displayMetrics
        rows += "Density" to "${metrics.densityDpi} dpi (x ${"%.0f".format(metrics.xdpi)}, y ${"%.0f".format(metrics.ydpi)})"
        return Section("Display", rows)
    }

    /** Remembers what Android's "make visible" dialog returned (seconds, or refused). */
    fun noteDiscoverable(context: Context, resultCode: Int) {
        val text = if (resultCode > 0) "accepted for $resultCode s" else "refused or not shown (result $resultCode)"
        context.getSharedPreferences(PREFS, Context.MODE_PRIVATE).edit { putString("discoverable", "$text, ${now()}") }
    }

    /**
     * Creates a Wi-Fi Direct group on 5 GHz and then on any band, as the receiver would, notes
     * each result and whether the station link stayed up, and removes the groups. Blocks for up
     * to a minute; call off the main thread with the receiver stopped.
     */
    fun testWifiDirect(context: Context): String {
        val results = mutableListOf<String>()
        val before = SharedNetwork.look(context)
        for ((label, band) in listOf("5 GHz" to WifiP2pConfig.GROUP_OWNER_BAND_5GHZ, "any band" to WifiP2pConfig.GROUP_OWNER_BAND_AUTO)) {
            val host = WifiDirect(context)
            val started = SystemClock.elapsedRealtime()
            val result = try {
                val n = host.start(Settings.generateWifiName("Test"), Settings.generatePassphrase(), 15_000, listOf(band))
                val station = SharedNetwork.look(context)
                val kept = if (before == null) "no station before" else if (station?.interfaceName == before.interfaceName) "station kept" else "station lost"
                "$label: ${n.frequencyMhz} MHz in ${SystemClock.elapsedRealtime() - started} ms, $kept"
            } catch (e: Exception) {
                "$label: ${e.message}"
            } finally {
                host.stop()
            }
            results += result
        }
        val text = results.joinToString("; ") + ", ${now()}"
        context.getSharedPreferences(PREFS, Context.MODE_PRIVATE).edit { putString("wifiDirectTest", text) }
        return text
    }

    /** The report as text. */
    fun text(sections: List<Section>): String = buildString {
        appendLine("CarPlay Receiver device report, ${now()}")
        for (section in sections) {
            appendLine()
            appendLine(section.title)
            for ((label, value) in section.rows) appendLine("  $label: $value")
        }
    }

    /** Saves the report in the app's files on shared storage (adb pull, or a file manager); returns the file. */
    fun save(context: Context, sections: List<Section>): File {
        val dir = context.getExternalFilesDir(null) ?: context.filesDir
        val stamp = SimpleDateFormat("yyyyMMdd-HHmmss", Locale.ROOT).format(Date())
        val model = "${Build.MANUFACTURER}-${Build.MODEL}".replace(Regex("[^A-Za-z0-9-]+"), "_")
        val file = File(dir, "device-report-$model-$stamp.txt")
        file.writeText(text(sections))
        return file
    }

    private fun yesNo(value: Boolean) = if (value) "yes" else "no"

    private fun now() = SimpleDateFormat("yyyy-MM-dd HH:mm", Locale.ROOT).format(Date())
}
