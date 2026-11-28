package rs.carplay.receiver

import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Test

class SettingsTest {
    private val settings = Settings(
        name = "Car", wifiName = "DIRECT-ab-Car", wifiPassphrase = "secret123", wifiMode = Settings.WIFI_DIRECT,
        homeWifiName = "", homeWifiPassphrase = "", homeWifiPassphraseSkipped = false, homeWifiPassphraseSsid = "",
        homeWifiPassphraseFromPhone = false, homeWifiNameFromPhone = false, overrideSize = false, overrideWidth = 1280,
        overrideHeight = 720, inputMode = Settings.INPUT_TOUCH, knobLayout = Settings.LAYOUT_ROTATE, verboseLog = false,
    )

    /** As on Linux (`Settings::restarts`): a new language alone shows at once and restarts nothing. */
    @Test
    fun aNewLanguageAloneRestartsNothing() {
        assertFalse(Settings.restarts(settings, settings))
        assertFalse(Settings.restarts(settings, settings.copy(language = "fr")))
        assertFalse(Settings.restarts(settings.copy(language = "ja"), settings.copy(language = AppLanguage.AUTOMATIC)))
        // The name (and the Wi-Fi network named after it) and the picture size restart it.
        assertTrue(Settings.restarts(settings, settings.copy(name = "Garage", wifiName = "DIRECT-ab-Garage")))
        assertTrue(Settings.restarts(settings, settings.copy(overrideSize = true)))
        assertTrue(Settings.restarts(settings, settings.copy(language = "ru", overrideWidth = 1920)))
    }

    @Test
    fun theWifiDirectNameFollowsTheReceiverName() {
        val made = Settings.generateWifiName("Android")
        assertTrue(made, Regex("^DIRECT-[A-Za-z0-9]{2}-Android$").matches(made))
        assertNull(Settings.wifiNameProblem(made, Settings.WIFI_DIRECT))
        val tag = made.substring(7, 9)
        assertEquals("DIRECT-$tag-My Car", Settings.followName(made, "My Car"))
        assertEquals(made, Settings.followName(made, "Android"))
        // Characters a group name drops, and the 32-byte limit, as when it was made.
        assertEquals("DIRECT-ab-Annas Car", Settings.followName("DIRECT-ab-Car", "Anna’s Car"))
        val long = Settings.followName("DIRECT-ab-Car", "A very long receiver name indeed")
        assertEquals("DIRECT-ab-A very long receiver n", long)
        assertEquals(32, long.toByteArray().size)
        assertEquals("DIRECT-ab-Car", Settings.followName(long, "Car"))
        assertEquals("DIRECT-ab-Car", Settings.followName("DIRECT-ab", ""))
    }

    @Test
    fun theInstallCodeIsFiveCapitalsOrDigits() {
        val seen = mutableSetOf<Char>()
        repeat(2_000) {
            val code = Settings.generateCode()
            assertEquals(code, 5, code.length)
            assertTrue(code, code.all { it in 'A'..'Z' || it in '0'..'9' })
            assertTrue(code, Settings.isCode(code))
            seen += code.toList()
        }
        // 10,000 draws over 36 characters: every one shows up.
        assertEquals(36, seen.size)
        assertEquals("CarPlay-K7Q2M", Settings.defaultName("K7Q2M"))
        assertFalse(Settings.isCode("k7q2m"))
        assertFalse(Settings.isCode("K7Q2"))
        assertFalse(Settings.isCode("K7Q2MM"))
        assertFalse(Settings.isCode("K7Q-M"))
    }

    @Test
    fun theInstallCodeIsDrawnOnceAndKept() {
        var stored: String? = null
        var writes = 0
        fun code() = Settings.installCode({ stored }, { stored = it; writes++ })
        val first = code()
        assertEquals(first, stored)
        assertEquals(first, code())
        assertEquals(first, code())
        assertEquals(1, writes)
        // Something that is not a code is replaced, once.
        stored = "Android"
        val second = code()
        assertTrue(second, Settings.isCode(second))
        assertEquals(second, code())
        assertEquals(2, writes)
        // The default name, and its Wi-Fi Direct name, fit.
        val name = Settings.defaultName(second)
        assertEquals("DIRECT-ab-$name", Settings.followName("DIRECT-ab-Android", name))
    }

    @Test
    fun aHotspotNameFollowsAsItself() {
        assertEquals("My Car", Settings.followName("Car", "My Car"))
        assertEquals("Car", Settings.followName("Car", "  "))
    }

    @Test
    fun aHotspotNameIsCutBetweenCharacters() {
        // 30 bytes and two 4-byte emoji: cutting to 32 bytes takes both whole, not half of one
        // (a lone surrogate, which becomes "?" in the network name).
        val car = "\uD83D\uDE97"
        assertEquals("x".repeat(30), Settings.hotspotName("x".repeat(30) + car + car))
        assertEquals("x".repeat(28) + car, Settings.hotspotName("x".repeat(28) + car + car))
    }
}
