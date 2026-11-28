package rs.carplay.receiver

import android.content.Context
import android.content.SharedPreferences
import android.content.res.Configuration
import android.hardware.display.DisplayManager
import android.view.Display
import androidx.core.content.edit
import java.security.SecureRandom

/**
 * What the receiver runs with. The user sets only the name, the CarPlay picture size and the
 * language (on the home screen's Settings page); everything else decides itself from the
 * device, and the network type, Wi-Fi Direct name and password and the input mode can be
 * overridden in the Developer section of debug builds. Kept in SharedPreferences; changes
 * apply when the receiver next starts, but for the language, which applies at once.
 */
data class Settings(
    /** The receiver name: the user's, or `CarPlay-` and the install's code ([defaultName]). */
    val name: String,
    val wifiName: String,
    val wifiPassphrase: String,
    /**
     * `direct` (Wi-Fi Direct group, head units), `hotspot` (local-only hotspot, API 36.1+;
     * Developer only) or `shared` (the home network this device is on; TVs).
     */
    val wifiMode: String,
    /**
     * The home network's name and password, for `shared`: the iPhone is told to join it. The name
     * is needed only where Android does not show it (Ethernet, or no location access).
     */
    val homeWifiName: String,
    val homeWifiPassphrase: String,
    /** The user chose to try without the password (asked once). */
    val homeWifiPassphraseSkipped: Boolean,
    /**
     * The network the password (or Skip) belongs to; empty: any. On another network they do
     * not apply, and the iPhone is asked again.
     */
    val homeWifiPassphraseSsid: String,
    /** The password, and the name, came from the iPhone: forgotten if it then does not connect. */
    val homeWifiPassphraseFromPhone: Boolean,
    val homeWifiNameFromPhone: Boolean,
    /** A fixed CarPlay picture size instead of the one worked out for this screen. */
    val overrideSize: Boolean,
    val overrideWidth: Int,
    val overrideHeight: Int,
    /** `touch`, `knob` (a remote; TVs) or `knobOnly`: what `/info` declares. */
    val inputMode: String,
    /** `rotate` or `tilt`: what Left and Right do on a remote. */
    val knobLayout: String,
    val verboseLog: Boolean,
    /**
     * The Language setting, as the home screen's saveSettings gives it
     * (`LanguageSetting::code`): [AppLanguage.AUTOMATIC] (stored as no value) or a language's
     * code (`fr`, `zh-Hans`). Saving a new one alone restarts nothing ([restarts]).
     */
    val language: String = AppLanguage.AUTOMATIC,
) {
    companion object {
        private const val PREFS = "settings"
        private const val LANGUAGE = "language"

        /** The receiver name until the user picks one: this, then the install's code. */
        const val NAME_PREFIX = "CarPlay-"

        /** The default name before install codes; installs still on it move to the new default. */
        const val LEGACY_DEFAULT_NAME = "Android"

        /** The install's code: [CODE_LENGTH] characters from [CODE_ALPHABET], drawn once. */
        const val CODE_ALPHABET = "ABCDEFGHIJKLMNOPQRSTUVWXYZ0123456789"
        const val CODE_LENGTH = 5
        private const val INSTALL_CODE = "installCode"
        const val WIFI_DIRECT = "direct"
        const val WIFI_HOTSPOT = "hotspot"
        const val WIFI_SHARED = "shared"
        const val INPUT_TOUCH = "touch"
        const val INPUT_KNOB = "knob"
        const val INPUT_KNOB_ONLY = "knobOnly"
        const val LAYOUT_ROTATE = "rotate"
        const val LAYOUT_TILT = "tilt"
        /** The Wi-Fi name was typed in the Developer section, so it does not follow the receiver name. */
        const val WIFI_NAME_BY_HAND = "wifiNameByHand"
        private val random = SecureRandom()
        private const val ALNUM = "ABCDEFGHJKLMNPQRSTUVWXYZabcdefghijkmnpqrstuvwxyz23456789"

        /**
         * Countries and territories that drive on the left (ISO 3166-1 alpha-2), where the
         * driver sits on the right and CarPlay's dock goes there. The US Virgin Islands drive on
         * the left in left-hand-drive cars, so they are not in the list.
         */
        val LEFT_HAND_TRAFFIC = setOf(
            "AG", "AI", "AU", "BB", "BD", "BM", "BN", "BS", "BT", "BW", "CC", "CK", "CX", "CY",
            "DM", "FJ", "FK", "GB", "GD", "GG", "GY", "HK", "ID", "IE", "IM", "IN", "JE", "JM",
            "JP", "KE", "KI", "KN", "KY", "LC", "LK", "LS", "MO", "MS", "MT", "MU", "MV", "MW",
            "MY", "MZ", "NA", "NF", "NP", "NR", "NU", "NZ", "PG", "PK", "PN", "SB", "SC", "SG",
            "SH", "SR", "SZ", "TC", "TH", "TK", "TL", "TO", "TT", "TV", "TZ", "UG", "VC", "VG",
            "WS", "ZA", "ZM", "ZW",
        )

        fun prefs(context: Context): SharedPreferences = context.getSharedPreferences(PREFS, Context.MODE_PRIVATE)

        /**
         * Loads the settings, generating and storing the Wi-Fi name and passphrase on first use.
         * The Wi-Fi name follows the receiver name unless it was typed in the Developer section
         * ([WIFI_NAME_BY_HAND]).
         */
        fun load(context: Context): Settings {
            val p = prefs(context)
            // Drawn at the first run, so each install has its own.
            val default = defaultName(context)
            // An install from before install codes still on the old default takes the new one; a
            // name the user typed stays.
            if (p.getString("name", null) == LEGACY_DEFAULT_NAME) p.edit(commit = true) { remove("name") }
            val name = p.getString("name", null)?.takeIf { it.isNotBlank() } ?: default
            if (!p.contains("wifiName") || !p.contains("wifiPassphrase")) {
                p.edit {
                    if (!p.contains("wifiName")) putString("wifiName", generateWifiName(name))
                    if (!p.contains("wifiPassphrase")) putString("wifiPassphrase", generatePassphrase())
                }
            }
            val wifiName = p.getString("wifiName", "") ?: ""
            val byHand = p.getBoolean(WIFI_NAME_BY_HAND, false)
            if (!byHand && wifiName.isNotEmpty()) {
                val following = followName(wifiName, name)
                if (following != wifiName) p.edit { putString("wifiName", following) }
            }
            val tv = Tv.isTv(context)
            val defaultWifiMode = if (tv) WIFI_SHARED else WIFI_DIRECT
            val defaultInput = if (tv) INPUT_KNOB else INPUT_TOUCH
            val wifiMode = p.getString("wifiMode", defaultWifiMode) ?: defaultWifiMode
            return Settings(
                name = name,
                // A hotspot has no required prefix, so it takes the receiver name itself.
                wifiName = if (!byHand && wifiMode == WIFI_HOTSPOT) {
                    hotspotName(name)
                } else {
                    p.getString("wifiName", "") ?: ""
                },
                wifiPassphrase = p.getString("wifiPassphrase", "") ?: "",
                wifiMode = wifiMode,
                homeWifiName = p.getString("homeWifiName", "") ?: "",
                homeWifiPassphrase = p.getString("homeWifiPassphrase", "") ?: "",
                homeWifiPassphraseSkipped = p.getBoolean("homeWifiPassphraseSkipped", false),
                homeWifiPassphraseSsid = p.getString("homeWifiPassphraseSsid", "") ?: "",
                homeWifiPassphraseFromPhone = p.getBoolean("homeWifiPassphraseFromPhone", false),
                homeWifiNameFromPhone = p.getBoolean("homeWifiNameFromPhone", false),
                overrideSize = p.getBoolean("overrideSize", false),
                overrideWidth = p.getInt("overrideWidth", 1280),
                overrideHeight = p.getInt("overrideHeight", 720),
                inputMode = p.getString("inputMode", defaultInput) ?: defaultInput,
                knobLayout = p.getString("knobLayout", LAYOUT_ROTATE) ?: LAYOUT_ROTATE,
                verboseLog = p.getBoolean("verboseLog", false),
                language = language(context),
            )
        }

        /** [Settings.language], as stored. */
        fun language(context: Context): String = prefs(context).getString(LANGUAGE, null) ?: AppLanguage.AUTOMATIC

        /** Keeps the Language setting ([Settings.language]); Automatic is stored as no value, as on Linux. */
        fun putLanguage(editor: SharedPreferences.Editor, language: String) {
            if (language.isEmpty() || language == AppLanguage.AUTOMATIC) editor.remove(LANGUAGE) else editor.putString(LANGUAGE, language)
        }

        /**
         * Whether the receiver starts again for settings saved as [after] where they were
         * [before]: for any change but the language, which shows at once (as on Linux,
         * `Settings::restarts` in carplay-ui).
         */
        fun restarts(before: Settings, after: Settings): Boolean = before.copy(language = after.language) != after

        /** Whether Android's dark theme is on: the home screen and CarPlay's night mode follow it. */
        fun dark(context: Context): Boolean =
            context.resources.configuration.uiMode and Configuration.UI_MODE_NIGHT_MASK == Configuration.UI_MODE_NIGHT_YES

        /** Right-hand drive (CarPlay's dock on the right) where the device's region drives on the left. */
        fun rightHandDrive(context: Context): Boolean = rightHandDrive(context.resources.configuration.locales[0].country)

        fun rightHandDrive(country: String): Boolean = country.uppercase() in LEFT_HAND_TRAFFIC

        /** 60 frames per second when the screen runs at 60 Hz or more, else 30. */
        fun fps(context: Context): Int {
            val display = context.getSystemService(DisplayManager::class.java)?.getDisplay(Display.DEFAULT_DISPLAY)
            val fastest = display?.supportedModes?.maxOfOrNull { it.refreshRate } ?: display?.refreshRate ?: 60f
            return fps(fastest)
        }

        fun fps(refreshRate: Float): Int = if (refreshRate >= 59f) 60 else 30

        /** Start at boot on head units; a TV is turned on to watch something else. */
        fun startOnBoot(context: Context): Boolean = !Tv.isTv(context)

        /**
         * Whether to ask for the microphone. Fire TV refuses it to apps without a dialog, and
         * TVs declare no microphone of their own; elsewhere it is used once granted.
         */
        fun asksForMicrophone(context: Context): Boolean = Tv.hasMicrophone(context) && !Tv.isFireTv(context)

        /** A new install code: [CODE_LENGTH] characters, each drawn uniformly from [CODE_ALPHABET]. */
        fun generateCode(random: java.util.Random = this.random): String =
            String(CharArray(CODE_LENGTH) { CODE_ALPHABET[random.nextInt(CODE_ALPHABET.length)] })

        fun isCode(text: String): Boolean = text.length == CODE_LENGTH && text.all { it in CODE_ALPHABET }

        /**
         * The install's code: the stored one, or a new one ([generateCode]) stored before it is
         * returned. A stored value that is not a code is replaced.
         */
        fun installCode(read: () -> String?, write: (String) -> Unit, random: java.util.Random = this.random): String =
            read()?.takeIf(::isCode) ?: generateCode(random).also(write)

        fun defaultName(code: String): String = NAME_PREFIX + code

        /** The receiver name until the user picks one: `CarPlay-` and this install's code. */
        @Synchronized
        fun defaultName(context: Context): String {
            val p = prefs(context)
            return defaultName(installCode({ p.getString(INSTALL_CODE, null) }, { p.edit(commit = true) { putString(INSTALL_CODE, it) } }))
        }

        /**
         * A Wi-Fi Direct group name: Android requires `DIRECT-` and two letters or digits first.
         * The rest is the receiver name, reduced to what fits in 32 bytes.
         */
        fun generateWifiName(receiverName: String): String =
            directName((1..2).map { ALNUM[random.nextInt(ALNUM.length)] }.joinToString(""), receiverName)

        private fun directName(tag: String, receiverName: String): String {
            val stem = receiverName.filter { it.isLetterOrDigit() || it == ' ' || it == '-' }.trim().ifEmpty { "Car" }
            var name = "DIRECT-$tag-$stem"
            while (name.toByteArray().size > 32) name = name.dropLast(1)
            return name.trimEnd()
        }

        /**
         * The network name for [receiverName]: a Wi-Fi Direct name keeps its two letters and takes
         * the receiver name after them; any other name becomes [hotspotName]. Android takes any
         * name that starts with `DIRECT-xy` when it creates the group
         * (`WifiP2pConfig.Builder.setNetworkName`, public API), so a rename applies at the next
         * start; iPhones get the name and password from the receiver at each connection.
         */
        fun followName(wifiName: String, receiverName: String): String {
            val tag = Regex("^DIRECT-([A-Za-z0-9]{2})(-.*)?$").matchEntire(wifiName)?.groupValues?.get(1)
            return if (tag != null) directName(tag, receiverName) else hotspotName(receiverName)
        }

        fun generatePassphrase(): String = (1..16).map { ALNUM[random.nextInt(ALNUM.length)] }.joinToString("")

        /** A hotspot name: the receiver name, reduced to what fits in 32 bytes, whole characters only. */
        fun hotspotName(receiverName: String): String {
            var name = receiverName.trim().ifEmpty { "Car" }
            while (name.toByteArray().size > 32) name = name.dropLast(Character.charCount(name.codePointBefore(name.length)))
            return name.trimEnd()
        }

        /** Why a Wi-Fi name is unusable for the network type `mode`, or null. */
        fun wifiNameProblem(name: String, mode: String): String? = when {
            name.isEmpty() -> if (mode == WIFI_SHARED) "Enter the home network's name" else "Enter a name"
            mode == WIFI_DIRECT && !Regex("^DIRECT-[A-Za-z0-9]{2}.*").matches(name) ->
                "Must start with DIRECT- and two letters or digits"
            name.toByteArray().size > 32 -> "At most 32 bytes"
            else -> null
        }

        fun passphraseProblem(passphrase: String): String? =
            if (passphrase.length !in 8..63) "8 to 63 characters" else null
    }
}
