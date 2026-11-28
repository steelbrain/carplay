package rs.carplay.receiver.ui

import androidx.compose.runtime.Composable
import androidx.compose.runtime.compositionLocalOf
import rs.carplay.receiver.Message

/**
 * The code of the language the app speaks ([rs.carplay.receiver.AppLanguage.code]), provided by
 * [ReceiverTheme]: what reads [words] or [shown] is composed again when it changes.
 */
val LocalLanguage = compositionLocalOf { "en" }

/** The catalog message [key] with these placeholder values, in the app's language ([Message]). */
@Composable
fun words(key: String, vararg args: Pair<String, Any>): String = Message(key, *args).shown()

/** The message in the app's language, again whenever the language changes. */
@Composable
fun Message.shown(): String {
    LocalLanguage.current
    return text()
}
