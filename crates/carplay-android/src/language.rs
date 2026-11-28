//! The language of the app: the home screen's, and that of the words Kotlin shows itself
//! (its notifications, its own pages, its toasts), all from carplay-ui's catalogs.
//!
//! The app sends Android's locale and the Language setting ([`set`], `Native.setLanguage`)
//! when it starts, when Android's configuration changes and when the setting is saved; the
//! language they resolve to stays here, and [`text`] (`Native.text`) gives a catalog message
//! in it. The home screen's model carries the same two values (`HomeModel.kt`), so its pages
//! speak the same language.

use std::sync::{Mutex, PoisonError};

use carplay_ui::i18n::{self, Arg};
use carplay_ui::{Language, LanguageSetting};
use serde_json::Value;

/// The language [`text`] speaks.
static LANGUAGE: Mutex<Language> = Mutex::new(Language::English);

/// The language for Android's locale `system_locale` (BCP 47, `fr-FR` or `zh-Hans-CN`: the
/// app's own if one is set, else the system's; what Automatic stands for, `None` English) and
/// the Language setting `setting` ([`LanguageSetting::code`]; unknown or `None`: Automatic).
pub fn resolve(system_locale: Option<&str>, setting: Option<&str>) -> Language {
    let system = system_locale
        .and_then(Language::from_locale)
        .unwrap_or_default();
    setting
        .and_then(LanguageSetting::from_code)
        .unwrap_or_default()
        .resolve(system)
}

/// [`resolve`]s the language and keeps it for [`text`]; returns it.
pub fn set(system_locale: Option<&str>, setting: Option<&str>) -> Language {
    let language = resolve(system_locale, setting);
    *LANGUAGE.lock().unwrap_or_else(PoisonError::into_inner) = language;
    language
}

/// The language [`set`] last.
pub fn current() -> Language {
    *LANGUAGE.lock().unwrap_or_else(PoisonError::into_inner)
}

/// The message `key` in the current language, with the values of its placeholders from
/// `args`, a JSON object (`{"phone": "Anna", "count": 2}`; see [`arg`]). An empty string for
/// a key no catalog has, never the key; `args` that are not an object fill no placeholder.
pub fn text(key: &str, args: Option<&str>) -> String {
    let args = args.map(parse_args).unwrap_or_default();
    let args: Vec<(&str, Arg)> = args
        .iter()
        .map(|(name, arg)| (name.as_str(), arg.clone()))
        .collect();
    i18n::text(current(), key, &args)
}

/// The placeholder values in a JSON object, by name.
fn parse_args(json: &str) -> Vec<(String, Arg)> {
    let Ok(Value::Object(map)) = serde_json::from_str::<Value>(json) else {
        return Vec::new();
    };
    map.iter()
        .filter_map(|(name, value)| Some((name.clone(), arg(value)?)))
        .collect()
}

/// A placeholder's value from JSON: a whole number from 0 up is a number (as `count`, it
/// picks the plural form), a string is text, as are other numbers and `true`/`false`;
/// `null`, lists and objects are no value.
pub fn arg(value: &Value) -> Option<Arg> {
    match value {
        Value::Number(n) => Some(
            n.as_u64()
                .map_or_else(|| Arg::Text(n.to_string()), Arg::Number),
        ),
        Value::String(text) => Some(Arg::Text(text.clone())),
        Value::Bool(b) => Some(Arg::Text(b.to_string())),
        Value::Null | Value::Array(_) | Value::Object(_) => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_locale_and_the_setting_resolve_as_carplay_ui_does() {
        let auto = Some("automatic");
        assert_eq!(resolve(Some("fr-FR"), auto), Language::French);
        assert_eq!(resolve(Some("zh-Hant-TW"), auto), Language::English);
        assert_eq!(
            resolve(Some("zh-Hans-CN"), auto),
            Language::ChineseSimplified
        );
        assert_eq!(resolve(Some("pt-PT"), None), Language::PortugueseBrazil);
        assert_eq!(resolve(Some("es-MX"), auto), Language::Spanish);
        assert_eq!(resolve(Some("de-DE"), auto), Language::English);
        assert_eq!(resolve(None, None), Language::English);
        // A chosen language wins over the locale; a code this version lacks is Automatic.
        assert_eq!(resolve(Some("fr-FR"), Some("ja")), Language::Japanese);
        assert_eq!(resolve(Some("ru-RU"), Some("tlh")), Language::Russian);
    }

    #[test]
    fn placeholders_come_from_a_json_object() {
        let args = parse_args(r#"{"phone": "Anna", "count": 2, "n": -1, "on": true, "x": null}"#);
        let find = |name: &str| args.iter().find(|(n, _)| n == name).map(|(_, a)| a.clone());
        assert_eq!(find("phone"), Some(Arg::Text("Anna".into())));
        assert_eq!(find("count"), Some(Arg::Number(2)));
        assert_eq!(find("n"), Some(Arg::Text("-1".into())));
        assert_eq!(find("on"), Some(Arg::Text("true".into())));
        assert_eq!(find("x"), None);
        assert_eq!(parse_args("[1]"), Vec::new());
        assert_eq!(parse_args("not json"), Vec::new());
    }

    /// The only test that sets the language (tests run in parallel).
    #[test]
    fn text_speaks_the_language_set_last() {
        assert_eq!(set(Some("ja-JP"), Some("ru")), Language::Russian);
        assert_eq!(current(), Language::Russian);
        assert_eq!(
            text("problems.more", Some(r#"{"count": 3}"#)),
            i18n::text(
                Language::Russian,
                "problems.more",
                &[("count", Arg::Number(3))]
            )
        );
        set(Some("en-US"), None);
        assert_eq!(text("problems.more", Some(r#"{"count": 1}"#)), "1 more");
        assert_eq!(text("no.such.key", None), "", "never the key");
    }
}
