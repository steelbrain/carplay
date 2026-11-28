package rs.carplay.receiver

/**
 * How to ask each video decoder for low latency.
 *
 * `KEY_LOW_LATENCY` (Android 11 and later) tells a decoder not to hold frames longer than the
 * codec needs. Newer Amlogic HEVC decoders (`c2.amlogic.hevc.decoder`, in Chromecast with Google
 * TV and Fire TV Cubes) accept it without an error and then show about one frame a second; their
 * vendor key `vendor.low-latency.enable` works instead. MediaTek decoders (most Fire TV sticks)
 * keep one or two frames unless `vdec-lowlatency` is set. Decoders ignore vendor keys they do
 * not know. Both reports are single-source; the device report lists what applies here.
 */
object DecoderQuirks {
    data class LowLatency(
        /** Set `KEY_LOW_LATENCY` (on Android 11 and later). */
        val standardKey: Boolean,
        /** Vendor keys to set to 1. */
        val vendorKeys: List<String>,
    ) {
        /** For the device report, or null when nothing differs from the default. */
        fun describe(): String? {
            if (standardKey && vendorKeys.isEmpty()) return null
            val parts = mutableListOf<String>()
            if (!standardKey) parts += "no KEY_LOW_LATENCY"
            parts += vendorKeys
            return parts.joinToString(" + ")
        }
    }

    private const val AMLOGIC_KEY = "vendor.low-latency.enable"
    private const val MEDIATEK_KEY = "vdec-lowlatency"

    fun lowLatency(decoderName: String, mime: String): LowLatency {
        val name = decoderName.lowercase()
        val hevc = mime.equals("video/hevc", ignoreCase = true)
        return when {
            "amlogic" in name -> LowLatency(standardKey = !hevc, vendorKeys = listOf(AMLOGIC_KEY))
            "mtk" in name || "mediatek" in name -> LowLatency(standardKey = true, vendorKeys = listOf(MEDIATEK_KEY))
            else -> LowLatency(standardKey = true, vendorKeys = emptyList())
        }
    }
}
