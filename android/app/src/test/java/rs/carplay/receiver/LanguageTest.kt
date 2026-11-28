package rs.carplay.receiver

import org.junit.Assert.assertEquals
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Test
import java.util.Locale

/**
 * The app's language, through the Rust library built for this computer (the Gradle task
 * `cargoHost`): Android's locale as [AppLanguage] picks it, resolved by `Native.setLanguage` as
 * the Linux receiver resolves its own, and the catalog's words in it (`Native.text`).
 */
class LanguageTest {
    private fun locales(vararg tags: String) = tags.map(Locale::forLanguageTag)

    /** The language for the system locale [tag] with the Language setting [setting]. */
    private fun resolve(tag: String, setting: String = AppLanguage.AUTOMATIC): String =
        Native.setLanguage(AppLanguage.automaticLocale(emptyList(), locales(tag)), setting)

    @Test
    fun automaticTakesTheAppsOwnLocaleElseTheSystems() {
        assertEquals("ja-JP", AppLanguage.automaticLocale(locales("ja-JP"), locales("fr-FR")))
        assertEquals("fr-FR", AppLanguage.automaticLocale(emptyList(), locales("fr-FR", "ja-JP")))
        assertNull(AppLanguage.automaticLocale(emptyList(), emptyList()))
        assertNull("no language", AppLanguage.automaticLocale(emptyList(), listOf(Locale.ROOT)))
    }

    @Test
    fun aLocaleNamesItsLanguageAsOnLinux() {
        // Traditional Chinese has no catalog, and Simplified would be the wrong script.
        assertEquals("en", resolve("zh-Hant-TW"))
        assertEquals("en", resolve("zh-TW"))
        assertEquals("en", resolve("zh-HK"))
        assertEquals("zh-Hans", resolve("zh-Hans-CN"))
        assertEquals("zh-Hans", resolve("zh-CN"))
        // Every Portuguese is Brazil's; every Spanish, French, ... that language.
        assertEquals("pt-BR", resolve("pt-PT"))
        assertEquals("pt-BR", resolve("pt-BR"))
        assertEquals("es", resolve("es-MX"))
        assertEquals("es", resolve("es-419"))
        assertEquals("fr", resolve("fr-CA"))
        assertEquals("ja", resolve("ja-JP"))
        assertEquals("ru", resolve("ru-RU"))
        assertEquals("it", resolve("it-IT"))
        // Regional preferences ride along as an extension (Android 14 and later).
        assertEquals("fr", resolve("fr-FR-u-mu-celsius"))
        assertEquals("en", resolve("de-DE"))
        assertEquals("en", Native.setLanguage(null, null))
    }

    @Test
    fun aChosenLanguageWinsOverTheLocale() {
        assertEquals("ja", resolve("fr-FR", "ja"))
        assertEquals("ru", resolve("de-DE", "ru"))
        assertEquals("zh-Hans", resolve("en-US", "zh-Hans"))
        // A code this version does not know is Automatic.
        assertEquals("fr", resolve("fr-FR", "tlh"))
    }

    @Test
    fun theWordsAreTheCatalogsWithTheirValues() {
        resolve("en-US")
        assertEquals("Connected to Anna’s iPhone", Message("android.notification.connected", "phone" to "Anna’s iPhone").text())
        // A count is a number, which picks the plural form.
        assertEquals("1 iPhone needs to pair again", Message("android.finding.pair-again.title-count", "count" to 1).text())
        assertEquals("3 iPhones need to pair again", Message("android.finding.pair-again.title-count", "count" to 3).text())
        assertEquals("Stop", Message("android.notification.stop").text())
        // A key the catalog lacks shows nothing, never the key.
        assertEquals("", Message("android.no-such-key").text())
        // A value goes in as it is, in the language chosen.
        resolve("en-US", "fr")
        val value = Message("settings.language.automatic-value", "language" to "日本語 *x*").text()
        assertTrue(value, value.contains("(日本語 *x*)"))
        resolve("en-US")
    }
}
