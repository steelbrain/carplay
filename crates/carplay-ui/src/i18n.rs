//! The languages the screens speak, and their words: one catalog per language in
//! `locales/` (`en.toml`, `fr.toml`, ...), embedded at build time.
//!
//! A message is looked up by key (`"main.waiting.title"`) in the catalog of the screen's
//! language, then in English's; a key no catalog has gives an empty string, never the key.
//! Messages name their placeholders, `{name}` or `{count}`: values that stay as they are
//! in every language (the receiver's or the iPhone's name, a network name, a number, a
//! code). Nothing else is put into a sentence: each sentence is a message of its own, and
//! one that differs by the device ("this car", "this TV") has a message per device.
//! A message with plural forms is a table of CLDR plural categories (`one`, `few`, `many`,
//! `other`), picked by the number in `count` with the language's own rules
//! ([`Language::plural`]).
//!
//! The format of the files, for translators, is described at the top of `locales/en.toml`.
//!
//! ```
//! use carplay_ui::i18n::{self, Arg, Language};
//!
//! assert_eq!(Language::from_locale("fr_CA.UTF-8"), Some(Language::French));
//! let value = i18n::text(
//!     Language::English,
//!     "settings.language.automatic-value",
//!     &[("language", Arg::from(Language::Japanese.name()))],
//! );
//! assert_eq!(value, "Automatic (日本語)");
//! ```

use std::borrow::Cow;
use std::collections::HashMap;
use std::fmt;
use std::sync::OnceLock;

/// A language of the screens.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum Language {
    /// English, the language every other catalog is translated from, and the fallback.
    #[default]
    English,
    /// Simplified Chinese (简体中文).
    ChineseSimplified,
    /// French (Français).
    French,
    /// Italian (Italiano).
    Italian,
    /// Japanese (日本語).
    Japanese,
    /// Brazilian Portuguese (Português (Brasil)), also for other Portuguese locales.
    PortugueseBrazil,
    /// Russian (Русский).
    Russian,
    /// Spanish (Español), for every Spanish locale.
    Spanish,
}

impl Language {
    /// Every language, in the order the Language page lists them.
    pub const ALL: [Self; 8] = [
        Self::English,
        Self::ChineseSimplified,
        Self::French,
        Self::Italian,
        Self::Japanese,
        Self::PortugueseBrazil,
        Self::Russian,
        Self::Spanish,
    ];

    /// The language's tag (BCP 47): the name of its catalog file, and how settings store
    /// the choice.
    pub const fn code(self) -> &'static str {
        match self {
            Self::English => "en",
            Self::ChineseSimplified => "zh-Hans",
            Self::French => "fr",
            Self::Italian => "it",
            Self::Japanese => "ja",
            Self::PortugueseBrazil => "pt-BR",
            Self::Russian => "ru",
            Self::Spanish => "es",
        }
    }

    /// The language with this [`code`](Self::code), in any letter case.
    pub fn from_code(code: &str) -> Option<Self> {
        Self::ALL
            .into_iter()
            .find(|language| language.code().eq_ignore_ascii_case(code.trim()))
    }

    /// The language's name in that language, as the Language page lists it whatever
    /// language the screens are in.
    pub const fn name(self) -> &'static str {
        match self {
            Self::English => "English",
            Self::ChineseSimplified => "简体中文",
            Self::French => "Français",
            Self::Italian => "Italiano",
            Self::Japanese => "日本語",
            Self::PortugueseBrazil => "Português (Brasil)",
            Self::Russian => "Русский",
            Self::Spanish => "Español",
        }
    }

    /// The language for a locale, or `None` when the screens do not speak it (they then
    /// use English). Takes POSIX names (`zh_CN.UTF-8`, `en_US@euro`, `C`) and BCP 47 tags
    /// (`zh-Hans-CN`, `pt-PT`, `es-419`), in any letter case:
    ///
    /// - `C` and `POSIX` are English;
    /// - Chinese is Simplified Chinese with the script `Hans`, or without a script unless
    ///   the region writes Traditional Chinese (Taiwan, Hong Kong, Macau); Traditional
    ///   Chinese (`Hant`) is not spoken, as platforms fall back from it to English rather
    ///   than to Simplified;
    /// - every Portuguese locale is Brazilian Portuguese, and every French, Italian,
    ///   Japanese, Russian, Spanish or English locale is that language.
    pub fn from_locale(locale: &str) -> Option<Self> {
        // POSIX: language[_territory][.codeset][@modifier]; BCP 47: language[-script][-region]...
        let base = locale.trim().split(['.', '@']).next().unwrap_or_default();
        let mut subtags = base.split(['_', '-']).filter(|tag| !tag.is_empty());
        let language = subtags.next()?.to_ascii_lowercase();
        Some(match language.as_str() {
            "c" | "posix" | "en" => Self::English,
            "fr" => Self::French,
            "it" => Self::Italian,
            "ja" => Self::Japanese,
            "pt" => Self::PortugueseBrazil,
            "ru" => Self::Russian,
            "es" => Self::Spanish,
            "zh" => {
                let mut traditional_region = false;
                for tag in subtags {
                    match tag.to_ascii_lowercase().as_str() {
                        "hans" => return Some(Self::ChineseSimplified),
                        "hant" => return None,
                        "tw" | "hk" | "mo" => traditional_region = true,
                        _ => {}
                    }
                }
                if traditional_region {
                    return None;
                }
                Self::ChineseSimplified
            }
            _ => return None,
        })
    }

    /// The CLDR plural category of the whole number `n` in this language (CLDR's rules
    /// for integers, so `v = 0` and `i = n`).
    pub fn plural(self, n: u64) -> Plural {
        // `many`: "e = 0 and i != 0 and i % 1000000 = 0 and v = 0" in CLDR's French, Italian,
        // Spanish and Portuguese rules: a whole number of millions ("1 million de minutes").
        let millions = n != 0 && n.is_multiple_of(1_000_000);
        match self {
            // one: i = 1 and v = 0
            Self::English => {
                if n == 1 {
                    Plural::One
                } else {
                    Plural::Other
                }
            }
            // Italian one: i = 1 and v = 0; Spanish one: n = 1
            Self::Italian | Self::Spanish => {
                if n == 1 {
                    Plural::One
                } else if millions {
                    Plural::Many
                } else {
                    Plural::Other
                }
            }
            // one: i = 0,1 (French), i = 0..1 (Portuguese, which is Brazil's rule; Portugal's
            // differs, but every Portuguese locale gets Brazilian Portuguese here)
            Self::French | Self::PortugueseBrazil => {
                if n <= 1 {
                    Plural::One
                } else if millions {
                    Plural::Many
                } else {
                    Plural::Other
                }
            }
            // one: v = 0 and i % 10 = 1 and i % 100 != 11
            // few: v = 0 and i % 10 = 2..4 and i % 100 != 12..14
            // many: v = 0 and (i % 10 = 0 or i % 10 = 5..9 or i % 100 = 11..14)
            // other: fractions, which no message shows
            Self::Russian => {
                let (tens, hundreds) = (n % 10, n % 100);
                if tens == 1 && hundreds != 11 {
                    Plural::One
                } else if (2..=4).contains(&tens) && !(12..=14).contains(&hundreds) {
                    Plural::Few
                } else {
                    Plural::Many
                }
            }
            Self::ChineseSimplified | Self::Japanese => Plural::Other,
        }
    }

    /// The plural categories each message with plural forms must have in this language,
    /// and the ones it may have besides (`many` for whole millions in French, Italian,
    /// Portuguese and Spanish; without it they use `other`).
    pub const fn plural_categories(self) -> (&'static [Plural], &'static [Plural]) {
        match self {
            Self::English => (&[Plural::One, Plural::Other], &[]),
            Self::French | Self::Italian | Self::PortugueseBrazil | Self::Spanish => {
                (&[Plural::One, Plural::Other], &[Plural::Many])
            }
            Self::Russian => (
                &[Plural::One, Plural::Few, Plural::Many, Plural::Other],
                &[],
            ),
            Self::ChineseSimplified | Self::Japanese => (&[Plural::Other], &[]),
        }
    }

    /// The position of the language in [`ALL`](Self::ALL).
    const fn index(self) -> usize {
        match self {
            Self::English => 0,
            Self::ChineseSimplified => 1,
            Self::French => 2,
            Self::Italian => 3,
            Self::Japanese => 4,
            Self::PortugueseBrazil => 5,
            Self::Russian => 6,
            Self::Spanish => 7,
        }
    }

    /// The text of the language's catalog file.
    pub(crate) const fn source(self) -> &'static str {
        match self {
            Self::English => include_str!("../locales/en.toml"),
            Self::ChineseSimplified => include_str!("../locales/zh-Hans.toml"),
            Self::French => include_str!("../locales/fr.toml"),
            Self::Italian => include_str!("../locales/it.toml"),
            Self::Japanese => include_str!("../locales/ja.toml"),
            Self::PortugueseBrazil => include_str!("../locales/pt-BR.toml"),
            Self::Russian => include_str!("../locales/ru.toml"),
            Self::Spanish => include_str!("../locales/es.toml"),
        }
    }
}

impl fmt::Display for Language {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.name())
    }
}

/// The Language setting: the system's language, or a language chosen on the screen.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum LanguageSetting {
    /// The system's language ([`HomeModel::system_language`](crate::HomeModel)).
    #[default]
    Automatic,
    /// This language, whatever the system's.
    Chosen(Language),
}

impl LanguageSetting {
    /// The language the screens use with this setting when the system's is `system`.
    pub fn resolve(self, system: Language) -> Language {
        match self {
            Self::Automatic => system,
            Self::Chosen(language) => language,
        }
    }

    /// How a settings file stores it: `"automatic"`, or the language's
    /// [`code`](Language::code).
    pub const fn code(self) -> &'static str {
        match self {
            Self::Automatic => "automatic",
            Self::Chosen(language) => language.code(),
        }
    }

    /// The setting stored as `code` ([`code`](Self::code)), or `None` for a code this
    /// version does not know.
    pub fn from_code(code: &str) -> Option<Self> {
        if code.trim().eq_ignore_ascii_case("automatic") {
            Some(Self::Automatic)
        } else {
            Language::from_code(code).map(Self::Chosen)
        }
    }
}

/// A CLDR plural category (<https://cldr.unicode.org/index/cldr-spec/plural-rules>).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Plural {
    Zero,
    One,
    Two,
    Few,
    Many,
    Other,
}

impl Plural {
    /// Every category, in CLDR's order.
    pub const ALL: [Self; 6] = [
        Self::Zero,
        Self::One,
        Self::Two,
        Self::Few,
        Self::Many,
        Self::Other,
    ];

    /// The category's name, as the catalogs write it: `"one"`, `"few"`, ...
    pub const fn name(self) -> &'static str {
        match self {
            Self::Zero => "zero",
            Self::One => "one",
            Self::Two => "two",
            Self::Few => "few",
            Self::Many => "many",
            Self::Other => "other",
        }
    }

    fn from_name(name: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|plural| plural.name() == name)
    }
}

/// A value for a placeholder.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Arg {
    /// Text shown as it is: a name, a network name, a code.
    Text(String),
    /// A whole number. As `count`, it picks the message's plural form.
    Number(u64),
}

impl fmt::Display for Arg {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Text(text) => f.write_str(text),
            Self::Number(n) => write!(f, "{n}"),
        }
    }
}

impl From<&str> for Arg {
    fn from(text: &str) -> Self {
        Self::Text(text.to_owned())
    }
}

impl From<String> for Arg {
    fn from(text: String) -> Self {
        Self::Text(text)
    }
}

impl From<&String> for Arg {
    fn from(text: &String) -> Self {
        Self::Text(text.clone())
    }
}

impl From<u32> for Arg {
    fn from(n: u32) -> Self {
        Self::Number(n.into())
    }
}

impl From<u64> for Arg {
    fn from(n: u64) -> Self {
        Self::Number(n)
    }
}

impl From<usize> for Arg {
    fn from(n: usize) -> Self {
        Self::Number(u64::try_from(n).unwrap_or(u64::MAX))
    }
}

/// A catalog message with the values of its placeholders, shown in the screen's language.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Message {
    /// The message's key, e.g. `"finding.rfkill-wifi.title"`.
    pub key: Cow<'static, str>,
    /// Placeholder names and their values.
    pub args: Vec<(Cow<'static, str>, Arg)>,
}

impl Message {
    /// The message `key`, without placeholder values yet.
    pub fn new(key: impl Into<Cow<'static, str>>) -> Self {
        Self {
            key: key.into(),
            args: Vec::new(),
        }
    }

    /// Gives the placeholder `name` this value.
    #[must_use]
    pub fn with(mut self, name: impl Into<Cow<'static, str>>, value: impl Into<Arg>) -> Self {
        self.args.push((name.into(), value.into()));
        self
    }

    /// The message in `language`, with its placeholders filled in.
    pub fn render(&self, language: Language) -> String {
        self.render_with(language, ToString::to_string)
    }

    /// As [`render`](Self::render), each placeholder's value written by `value`.
    pub(crate) fn render_with(&self, language: Language, value: impl Fn(&Arg) -> String) -> String {
        let arg = |name: &str| {
            self.args
                .iter()
                .find(|(n, _)| n == name)
                .map(|(_, arg)| value(arg))
        };
        render(
            language,
            &self.key,
            count(self.args.iter().map(|(n, a)| (&**n, a))),
            &arg,
        )
    }
}

/// Words for the screen: a catalog message, shown in the screen's language, or text shown
/// as it is.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Text {
    /// A catalog message.
    Message(Message),
    /// Shown as it is, in every language (words the catalogs do not have, such as
    /// `carplay check`'s own for a problem with no message of its own).
    Plain(String),
}

impl Text {
    /// The catalog message `key` without placeholders.
    pub fn message(key: impl Into<Cow<'static, str>>) -> Self {
        Self::Message(Message::new(key))
    }

    /// Text shown as it is.
    pub fn plain(text: impl Into<String>) -> Self {
        Self::Plain(text.into())
    }

    /// Words as a platform sends them as a string (Android's JSON): the catalog message
    /// `text` names if it is a key ([`has_message`]), else `text` shown as it is.
    pub fn key_or_plain(text: String) -> Self {
        if has_message(&text) {
            Self::Message(Message::new(text))
        } else {
            Self::Plain(text)
        }
    }

    /// The words in `language`.
    pub fn render(&self, language: Language) -> String {
        match self {
            Self::Message(message) => message.render(language),
            Self::Plain(text) => text.clone(),
        }
    }

    /// The words in `language`, for text whose `*starred*` parts are semibold
    /// ([`paragraph`](crate::widgets::paragraph)): a placeholder's value is shown as it is,
    /// asterisks and all.
    pub(crate) fn render_rich(&self, language: Language) -> String {
        match self {
            Self::Message(message) => message.render_with(language, |arg| match arg {
                Arg::Text(text) => crate::widgets::literal(text),
                Arg::Number(n) => n.to_string(),
            }),
            Self::Plain(text) => text.clone(),
        }
    }
}

impl Default for Text {
    /// No words.
    fn default() -> Self {
        Self::Plain(String::new())
    }
}

impl From<Message> for Text {
    fn from(message: Message) -> Self {
        Self::Message(message)
    }
}

/// The message `key` in `language`, or in English if `language`'s catalog lacks it, with
/// `args` in its placeholders; an empty string if no catalog has it. A placeholder without
/// a value is left out. The number in `count` picks the plural form.
pub fn text(language: Language, key: &str, args: &[(&str, Arg)]) -> String {
    let arg = |name: &str| {
        args.iter()
            .find(|(n, _)| *n == name)
            .map(|(_, arg)| arg.to_string())
    };
    render(
        language,
        key,
        count(args.iter().map(|(n, a)| (*n, a))),
        &arg,
    )
}

/// Whether the English catalog, and so every catalog, has the message `key`: a key a
/// platform names must pass this, or the message shows nothing.
pub fn has_message(key: &str) -> bool {
    catalog(Language::English).messages.contains_key(key)
}

/// The number in the `count` argument.
fn count<'a>(mut args: impl Iterator<Item = (&'a str, &'a Arg)>) -> Option<u64> {
    args.find_map(|(name, arg)| match (name, arg) {
        ("count", Arg::Number(n)) => Some(*n),
        _ => None,
    })
}

fn render(
    language: Language,
    key: &str,
    count: Option<u64>,
    arg: &dyn Fn(&str) -> Option<String>,
) -> String {
    let english = (Language::English, catalog(Language::English));
    render_from([(language, catalog(language)), english], key, count, arg)
}

/// [`render`] from these catalogs, the first that has `key`.
fn render_from(
    catalogs: [(Language, &Catalog); 2],
    key: &str,
    count: Option<u64>,
    arg: &dyn Fn(&str) -> Option<String>,
) -> String {
    let found = catalogs
        .into_iter()
        .find_map(|(language, catalog)| Some((language, catalog.messages.get(key)?)));
    let Some((language, entry)) = found else {
        return String::new();
    };
    let pattern = match entry {
        Entry::Simple(pattern) => pattern,
        Entry::Plural(forms) => {
            let wanted = count.map_or(Plural::Other, |n| language.plural(n));
            let form = |plural: Plural| forms.iter().find(|(p, _)| *p == plural);
            match form(wanted).or_else(|| form(Plural::Other)) {
                Some((_, pattern)) => pattern,
                None => return String::new(),
            }
        }
    };
    let mut out = String::new();
    for piece in &pattern.0 {
        match piece {
            Piece::Literal(text) => out.push_str(text),
            Piece::Arg(name) => {
                if let Some(value) = arg(name) {
                    out.push_str(&value);
                }
            }
        }
    }
    out
}

/// The parsed catalog of `language` (empty if its file does not parse; the tests make
/// sure every file does).
pub(crate) fn catalog(language: Language) -> &'static Catalog {
    static CATALOGS: [OnceLock<Catalog>; 8] = [const { OnceLock::new() }; 8];
    CATALOGS[language.index()].get_or_init(|| Catalog::parse(language.source()).unwrap_or_default())
}

/// The top-level key of a non-English catalog that lists the messages whose text is the
/// same as English's on purpose (see `locales/en.toml`).
pub(crate) const SAME_AS_ENGLISH: &str = "same-as-english";

/// One language's messages.
#[derive(Debug, Default)]
pub(crate) struct Catalog {
    /// Every message, by its full key (`"main.waiting.title"`).
    pub messages: HashMap<String, Entry>,
    /// [`SAME_AS_ENGLISH`].
    pub same_as_english: Vec<String>,
}

/// A message: one text, or one per plural category.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Entry {
    Simple(Pattern),
    Plural(Vec<(Plural, Pattern)>),
}

#[cfg(test)]
impl Entry {
    /// Its texts: one, or one per plural category.
    pub fn patterns(&self) -> Vec<&Pattern> {
        match self {
            Self::Simple(pattern) => vec![pattern],
            Self::Plural(forms) => forms.iter().map(|(_, pattern)| pattern).collect(),
        }
    }
}

/// A message's text, split at its placeholders.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Pattern(pub Vec<Piece>);

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Piece {
    Literal(String),
    /// A placeholder, by name.
    Arg(String),
}

impl Pattern {
    /// Splits `text` at its `{name}` placeholders. A brace that does not open or close a
    /// placeholder named with lower-case letters, digits and `_` is an error.
    pub fn parse(text: &str) -> Result<Self, String> {
        let mut pieces = Vec::new();
        let mut rest = text;
        while let Some(open) = rest.find(['{', '}']) {
            if rest[open..].starts_with('}') {
                return Err(format!("a lone \u{201c}}}\u{201d} in {text:?}"));
            }
            let after = &rest[open + 1..];
            let close = after
                .find('}')
                .ok_or_else(|| format!("an unclosed \u{201c}{{\u{201d} in {text:?}"))?;
            let name = &after[..close];
            let valid = name.starts_with(|c: char| c.is_ascii_lowercase())
                && name
                    .chars()
                    .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_');
            if !valid {
                return Err(format!("{{{name}}} is not a placeholder name, in {text:?}"));
            }
            if open > 0 {
                pieces.push(Piece::Literal(rest[..open].to_owned()));
            }
            pieces.push(Piece::Arg(name.to_owned()));
            rest = &after[close + 1..];
        }
        if !rest.is_empty() {
            pieces.push(Piece::Literal(rest.to_owned()));
        }
        Ok(Self(pieces))
    }

    /// The names of its placeholders, sorted, each once.
    #[cfg(test)]
    pub fn placeholders(&self) -> Vec<&str> {
        let mut names: Vec<&str> = self
            .0
            .iter()
            .filter_map(|piece| match piece {
                Piece::Arg(name) => Some(name.as_str()),
                Piece::Literal(_) => None,
            })
            .collect();
        names.sort_unstable();
        names.dedup();
        names
    }

    /// The text as the catalog writes it.
    #[cfg(test)]
    pub fn source(&self) -> String {
        self.0
            .iter()
            .map(|piece| match piece {
                Piece::Literal(text) => text.clone(),
                Piece::Arg(name) => format!("{{{name}}}"),
            })
            .collect()
    }
}

impl Catalog {
    /// Parses a catalog file: tables group messages, a string is a message, and a table
    /// whose `other` is a string is a message with plural forms (so no message is named
    /// after a plural category).
    pub fn parse(source: &str) -> Result<Self, String> {
        let table: toml::Table = toml::from_str(source).map_err(|err| err.to_string())?;
        let mut catalog = Self::default();
        for (key, value) in &table {
            if key == SAME_AS_ENGLISH {
                let list = value
                    .as_array()
                    .ok_or_else(|| format!("{SAME_AS_ENGLISH} is not a list"))?;
                for item in list {
                    let key = item
                        .as_str()
                        .ok_or_else(|| format!("{SAME_AS_ENGLISH} holds {item}, not a key"))?;
                    catalog.same_as_english.push(key.to_owned());
                }
                continue;
            }
            catalog.add(key, value)?;
        }
        Ok(catalog)
    }

    fn add(&mut self, key: &str, value: &toml::Value) -> Result<(), String> {
        let valid = |segment: &str| {
            !segment.is_empty()
                && segment
                    .chars()
                    .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-')
        };
        if !key.split('.').all(valid) {
            return Err(format!(
                "{key}: keys are lower-case letters, digits and \u{201c}-\u{201d}"
            ));
        }
        let entry = match value {
            toml::Value::String(text) => {
                Entry::Simple(Pattern::parse(text).map_err(|e| format!("{key}: {e}"))?)
            }
            // A group may hold a group named `other`; a message's `other` is text.
            toml::Value::Table(table) if table.get("other").is_some_and(toml::Value::is_str) => {
                let mut forms = Vec::new();
                for (name, text) in table {
                    let plural = Plural::from_name(name)
                        .ok_or_else(|| format!("{key}.{name}: not a plural category"))?;
                    let text = text
                        .as_str()
                        .ok_or_else(|| format!("{key}.{name}: not a string"))?;
                    let pattern = Pattern::parse(text).map_err(|e| format!("{key}.{name}: {e}"))?;
                    forms.push((plural, pattern));
                }
                forms.sort_by_key(|(plural, _)| *plural);
                Entry::Plural(forms)
            }
            toml::Value::Table(table) => {
                for (name, value) in table {
                    self.add(&format!("{key}.{name}"), value)?;
                }
                return Ok(());
            }
            other => return Err(format!("{key}: {other} is not a message")),
        };
        self.messages.insert(key.to_owned(), entry);
        Ok(())
    }
}

#[cfg(test)]
mod tests;
