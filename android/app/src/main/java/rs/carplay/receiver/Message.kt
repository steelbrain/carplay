package rs.carplay.receiver

/**
 * Words from the Rust catalog (`crates/carplay-ui/locales/en.toml`, docs/design/ui.md 3.2): a
 * message's key and the values of its placeholders, in the language the app speaks
 * ([AppLanguage]). The one catalog is the source of every word the app shows; Android's
 * `strings.xml` holds only the app's label.
 *
 * A value is a name, a network name, a code or a number, shown as it is in every language
 * (a whole number in `count` picks the message's plural form); nothing else goes into a
 * sentence. A sentence that names the device has a message for each kind ([HomeModel.Device.pick]).
 * Every key named here must be in `en.toml`: `the_android_app_names_only_keys_english_has` in
 * `crates/carplay-ui/src/i18n/tests.rs` reads each `Message("...")` and `pick("...", "...")`
 * of the app's sources.
 */
data class Message(val key: String, val args: List<Pair<String, Any>>) {
    constructor(key: String, vararg args: Pair<String, Any>) : this(key, args.toList())

    /** As `crates/carplay-android/src/home.rs` reads it (`TextJson`). */
    fun json(): String = if (args.isEmpty()) "{\"key\":${HomeModel.str(key)}}" else "{\"key\":${HomeModel.str(key)},\"args\":${argsJson()}}"

    /** The placeholders' values as a JSON object (`Native.text`). */
    fun argsJson(): String = args.joinToString(",", "{", "}") { (name, value) ->
        "${HomeModel.str(name)}:" + when (value) {
            is Int, is Long -> value.toString()
            else -> HomeModel.str(value.toString())
        }
    }

    /** The words in the app's language now (Rust's catalog, through [Native.text]). */
    fun text(): String = Native.text(key, argsJson())
}
