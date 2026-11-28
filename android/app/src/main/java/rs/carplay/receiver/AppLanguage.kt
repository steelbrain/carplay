package rs.carplay.receiver

import android.app.LocaleManager
import android.content.Context
import android.content.res.Resources
import android.os.Build
import android.os.LocaleList
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.StateFlow
import kotlinx.coroutines.flow.asStateFlow
import java.util.Locale

/**
 * The language of the app's words: the home screen's (carplay-ui) and the app's own
 * (notifications, its pages, toasts), all from the Rust catalogs (`crates/carplay-ui/locales`,
 * docs/design/ui.md 3).
 *
 * The Language setting ([Settings.language], chosen on the home screen's Settings page) is
 * the source of truth: Automatic, the default, or one of the eight languages. Automatic takes
 * the language Android gives the app: its own per-app language if one is set (Android 13 and
 * later, `LocaleManager.getApplicationLocales`), else the system's first. The app never sets
 * Android's per-app language itself, and declares no locale config, so Android's settings
 * offer no language page for it that could say otherwise; one set from outside (`adb shell
 * cmd locale set-app-locales`) is what Automatic follows.
 *
 * [apply] sends both to Rust (`Native.setLanguage`), which resolves them as the Linux receiver
 * does (`Language::from_locale`: zh-Hant is English, pt-PT Português (Brasil), es-MX Español)
 * and keeps the language for `Native.text`; [code] tells the screens and the service when it
 * changes.
 */
object AppLanguage {
    /** [Settings.language] for Automatic (`LanguageSetting::code`). */
    const val AUTOMATIC = "automatic"

    private val _code = MutableStateFlow("en")

    /** The code of the language the app speaks now (`Language::code`: `en`, `zh-Hans`, `fr`, ...). */
    val code: StateFlow<String> = _code.asStateFlow()

    /** What Automatic stands for, as [apply] last sent it: a BCP 47 tag, or null for none. */
    @Volatile
    var systemLocale: String? = null
        private set

    /**
     * Reads Android's locale and the Language setting and gives them to Rust: when the app
     * starts, when Android's configuration changes (a new system or per-app language) and when
     * the setting is saved.
     */
    fun apply(context: Context) {
        val locale = systemLocale(context)
        systemLocale = locale
        val code = Native.setLanguage(locale, Settings.language(context))
        if (code == _code.value) return
        _code.value = code
        // The service's notification follows [code] (ReceiverService); its channels' names are
        // the app's, whether it runs or not.
        App.createChannels(context)
    }

    /** What Automatic stands for on this device now ([automaticLocale]). */
    fun systemLocale(context: Context): String? = if (Build.VERSION.SDK_INT >= 33) {
        val manager = context.getSystemService(LocaleManager::class.java)
        automaticLocale(list(manager?.applicationLocales), list(manager?.systemLocales))
    } else {
        automaticLocale(emptyList(), list(Resources.getSystem().configuration.locales))
    }

    /**
     * The locale Automatic stands for, as a BCP 47 tag: the app's own first locale if it has
     * one ([app]), else the system's first; null when neither names a language.
     */
    fun automaticLocale(app: List<Locale>, system: List<Locale>): String? =
        (app.firstOrNull() ?: system.firstOrNull())?.toLanguageTag()?.takeIf { it != "und" }

    private fun list(locales: LocaleList?): List<Locale> =
        if (locales == null) emptyList() else (0 until locales.size()).map { locales[it] }
}
