//! The catalogs against English's, the plural rules, locale names, lookups, and the keys
//! the sources use.
//!
//! `cargo test -p carplay-ui --lib i18n -- --nocapture` lists the messages each language
//! still has in English. `cargo test -p carplay-ui --lib -- --ignored sync_catalogs`
//! brings the other catalogs in line with `en.toml` (its keys, order and notes), keeping
//! their translations, after English changed.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;
use std::path::{Path, PathBuf};

use super::*;

fn english() -> &'static Catalog {
    catalog(Language::English)
}

fn others() -> impl Iterator<Item = Language> {
    Language::ALL
        .into_iter()
        .filter(|&language| language != Language::English)
}

/// The number of semibold parts (`*...*`, where `**` is an asterisk) in `text`, or `None`
/// if an asterisk is left open.
fn semibold_parts(text: &str) -> Option<usize> {
    let mut parts = 0;
    let mut open = false;
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        if c != '*' || chars.next_if_eq(&'*').is_some() {
            continue;
        }
        if !open {
            parts += 1;
        }
        open = !open;
    }
    (!open).then_some(parts)
}

#[test]
fn every_catalog_parses() {
    for language in Language::ALL {
        if let Err(err) = Catalog::parse(language.source()) {
            panic!("locales/{}.toml: {err}", language.code());
        }
    }
    assert!(!english().messages.is_empty());
    assert!(english().same_as_english.is_empty(), "English is English");
}

/// Everything wrong with `language`'s catalog against English's, one line each.
fn problems(language: Language) -> Vec<String> {
    let file = format!("locales/{}.toml", language.code());
    let Ok(catalog) = Catalog::parse(language.source()) else {
        return vec![format!("{file} does not parse")];
    };
    let (required, allowed) = language.plural_categories();
    let mut out = Vec::new();
    let english = english();
    let keys = |c: &Catalog| c.messages.keys().cloned().collect::<BTreeSet<_>>();
    let (theirs, ours) = (keys(&catalog), keys(english));
    for key in ours.difference(&theirs) {
        out.push(format!("{file}: {key} is missing"));
    }
    for key in theirs.difference(&ours) {
        out.push(format!("{file}: {key} is not in English"));
    }
    for (key, entry) in &catalog.messages {
        let Some(source) = english.messages.get(key) else {
            continue;
        };
        let wanted = source.patterns()[source.patterns().len() - 1].placeholders();
        let wanted_bold = source
            .patterns()
            .first()
            .and_then(|p| semibold_parts(&p.source()));
        match (source, entry) {
            (Entry::Simple(_), Entry::Plural(_)) => {
                out.push(format!("{file}: {key} has plural forms, English has none"));
            }
            (Entry::Plural(_), Entry::Simple(_)) => {
                out.push(format!("{file}: {key} needs plural forms"));
            }
            (_, Entry::Plural(forms)) => {
                let have: Vec<Plural> = forms.iter().map(|(p, _)| *p).collect();
                for plural in required {
                    if !have.contains(plural) {
                        out.push(format!("{file}: {key} lacks the form {}", plural.name()));
                    }
                }
                for plural in &have {
                    if !required.contains(plural) && !allowed.contains(plural) {
                        out.push(format!(
                            "{file}: {key} has the form {}, which {} does not use",
                            plural.name(),
                            language.name()
                        ));
                    }
                }
            }
            (_, Entry::Simple(_)) => {}
        }
        for pattern in entry.patterns() {
            let text = pattern.source();
            if pattern.placeholders() != wanted {
                out.push(format!(
                    "{file}: {key} has the placeholders {:?}, English {wanted:?}: {text:?}",
                    pattern.placeholders()
                ));
            }
            match semibold_parts(&text) {
                None => out.push(format!("{file}: {key} leaves a * open: {text:?}")),
                bold if bold != wanted_bold => out.push(format!(
                    "{file}: {key} has {} semibold parts, English {}: {text:?}",
                    bold.unwrap_or_default(),
                    wanted_bold.unwrap_or_default()
                )),
                _ => {}
            }
        }
    }
    for key in &catalog.same_as_english {
        let same = |c: &Catalog| c.messages.get(key).map(|e| e.patterns()[0].source());
        if same(english).is_none() {
            out.push(format!(
                "{file}: {SAME_AS_ENGLISH} names {key}, which English lacks"
            ));
        } else if same(&catalog) != same(english) {
            out.push(format!(
                "{file}: {SAME_AS_ENGLISH} names {key}, which is translated"
            ));
        }
    }
    out
}

#[test]
fn every_catalog_has_the_keys_placeholders_and_plural_forms_of_english() {
    let problems: Vec<String> = Language::ALL.into_iter().flat_map(problems).collect();
    assert!(problems.is_empty(), "\n{}", problems.join("\n"));
}

#[test]
fn english_has_its_plural_forms_and_closes_every_asterisk() {
    let (required, _) = Language::English.plural_categories();
    for (key, entry) in &english().messages {
        if let Entry::Plural(forms) = entry {
            let have: Vec<Plural> = forms.iter().map(|(p, _)| *p).collect();
            assert_eq!(have, required, "{key}");
            let placeholders: Vec<Vec<&str>> =
                forms.iter().map(|(_, p)| p.placeholders()).collect();
            assert!(
                placeholders.iter().all(|p| p == &placeholders[0]),
                "{key}: every form has the same placeholders"
            );
        }
        for pattern in entry.patterns() {
            assert!(semibold_parts(&pattern.source()).is_some(), "{key}");
        }
    }
}

/// A sentence that names the device has a message for each kind (`Device::pick`): a key
/// ending in `.car` has the same key ending in `.tv`, and the other way round. Every
/// catalog has English's keys, so every language has both.
#[test]
fn every_message_for_a_car_has_one_for_a_tv() {
    let messages = &english().messages;
    for key in messages.keys() {
        let other = if let Some(stem) = key.strip_suffix(".car") {
            format!("{stem}.tv")
        } else if let Some(stem) = key.strip_suffix(".tv") {
            format!("{stem}.car")
        } else {
            continue;
        };
        assert!(messages.contains_key(&other), "{key} has no {other}");
    }
}

/// The messages of `language` still in English: the same text, and not listed in its
/// `same-as-english`.
fn untranslated(language: Language) -> Vec<String> {
    let Ok(catalog) = Catalog::parse(language.source()) else {
        return Vec::new();
    };
    let english = english();
    let mut keys: Vec<String> = catalog
        .messages
        .iter()
        .filter(|(key, entry)| {
            let Some(source) = english.messages.get(*key) else {
                return false;
            };
            let texts = |e: &Entry| e.patterns().iter().map(|p| p.source()).collect::<Vec<_>>();
            let ours = texts(source);
            texts(entry).iter().any(|text| ours.contains(text))
                && !catalog.same_as_english.contains(key)
        })
        .map(|(key, _)| key.clone())
        .collect();
    keys.sort();
    keys
}

/// Lists what each language still has in English (with `--nocapture`); never fails.
#[test]
fn untranslated_messages_are_listed() {
    let total = english().messages.len();
    for language in others() {
        let keys = untranslated(language);
        eprintln!(
            "{} ({}): {} of {total} messages untranslated{}",
            language.name(),
            language.code(),
            keys.len(),
            if keys.is_empty() {
                String::new()
            } else {
                format!(": {}", keys.join(", "))
            }
        );
    }
}

/// For when every language is done: `--ignored every_message_is_translated`.
#[test]
#[ignore = "fails until every catalog is translated"]
fn every_message_is_translated() {
    let left: Vec<String> = others()
        .flat_map(|language| {
            untranslated(language)
                .into_iter()
                .map(move |key| format!("{}: {key}", language.code()))
        })
        .collect();
    assert!(left.is_empty(), "\n{}", left.join("\n"));
}

#[test]
fn plural_rules_follow_cldr_for_whole_numbers() {
    use Plural::{Few, Many, One, Other};
    let cases: [(Language, &[(u64, Plural)]); 8] = [
        (
            Language::English,
            &[(0, Other), (1, One), (2, Other), (11, Other), (21, Other)],
        ),
        (
            Language::French,
            &[
                (0, One),
                (1, One),
                (2, Other),
                (100, Other),
                (1_000_000, Many),
            ],
        ),
        (
            Language::PortugueseBrazil,
            &[(0, One), (1, One), (2, Other), (2_000_000, Many)],
        ),
        (
            Language::Italian,
            &[
                (0, Other),
                (1, One),
                (2, Other),
                (1_000_000, Many),
                (1_000_001, Other),
            ],
        ),
        (
            Language::Spanish,
            &[(0, Other), (1, One), (5, Other), (3_000_000, Many)],
        ),
        (
            Language::Russian,
            &[
                (0, Many),
                (1, One),
                (2, Few),
                (4, Few),
                (5, Many),
                (11, Many),
                (12, Many),
                (14, Many),
                (21, One),
                (22, Few),
                (25, Many),
                (101, One),
                (111, Many),
                (112, Many),
                (122, Few),
                (1_000_000, Many),
            ],
        ),
        (
            Language::ChineseSimplified,
            &[(0, Other), (1, Other), (2, Other)],
        ),
        (Language::Japanese, &[(1, Other), (1_000_000, Other)]),
    ];
    for (language, numbers) in cases {
        for &(n, plural) in numbers {
            assert_eq!(language.plural(n), plural, "{language:?} {n}");
        }
        let (required, allowed) = language.plural_categories();
        for n in 0..2_000_000 {
            let plural = language.plural(n);
            assert!(
                required.contains(&plural) || allowed.contains(&plural),
                "{language:?} {n}: {plural:?} is a category it lists"
            );
        }
    }
}

#[test]
fn locales_name_their_language() {
    use Language::{
        ChineseSimplified, English, French, Italian, Japanese, PortugueseBrazil, Russian, Spanish,
    };
    let cases: &[(&str, Option<Language>)] = &[
        // POSIX
        ("zh_CN.UTF-8", Some(ChineseSimplified)),
        ("zh_SG.GB2312", Some(ChineseSimplified)),
        ("zh_TW.UTF-8", None),
        ("zh_HK.Big5-HKSCS", None),
        ("pt_BR", Some(PortugueseBrazil)),
        ("pt_PT.UTF-8", Some(PortugueseBrazil)),
        ("C", Some(English)),
        ("C.UTF-8", Some(English)),
        ("POSIX", Some(English)),
        ("en_US@euro", Some(English)),
        ("en_GB.ISO-8859-15@euro", Some(English)),
        ("fr_FR.UTF-8", Some(French)),
        ("de_DE.UTF-8", None),
        ("it_IT", Some(Italian)),
        ("ja_JP.eucJP", Some(Japanese)),
        ("ru_RU.KOI8-R", Some(Russian)),
        ("es_MX.UTF-8", Some(Spanish)),
        ("sr_RS@latin", None),
        // BCP 47
        ("zh-Hans-CN", Some(ChineseSimplified)),
        ("zh-Hans", Some(ChineseSimplified)),
        ("zh-CN", Some(ChineseSimplified)),
        ("zh", Some(ChineseSimplified)),
        ("zh-TW", None),
        ("zh-Hant", None),
        ("zh-Hant-TW", None),
        ("zh-Hans-HK", Some(ChineseSimplified)),
        ("zh-MO", None),
        ("pt-PT", Some(PortugueseBrazil)),
        ("pt-BR", Some(PortugueseBrazil)),
        ("es-419", Some(Spanish)),
        ("es-ES", Some(Spanish)),
        ("ja-JP", Some(Japanese)),
        ("ja-JP-u-ca-japanese", Some(Japanese)),
        ("fr-CA", Some(French)),
        ("RU", Some(Russian)),
        ("en", Some(English)),
        ("ko-KR", None),
        ("und", None),
        ("", None),
        ("  ", None),
        ("-", None),
        (".UTF-8", None),
    ];
    for &(locale, language) in cases {
        assert_eq!(Language::from_locale(locale), language, "{locale:?}");
    }
}

#[test]
fn codes_and_settings_round_trip() {
    for language in Language::ALL {
        assert_eq!(Language::from_code(language.code()), Some(language));
        assert_eq!(
            Language::from_code(&language.code().to_uppercase()),
            Some(language)
        );
        let chosen = LanguageSetting::Chosen(language);
        assert_eq!(LanguageSetting::from_code(chosen.code()), Some(chosen));
        assert_eq!(chosen.resolve(Language::Russian), language);
        assert_eq!(
            LanguageSetting::Automatic.resolve(language),
            language,
            "the system's"
        );
    }
    assert_eq!(
        LanguageSetting::from_code("automatic"),
        Some(LanguageSetting::Automatic)
    );
    assert_eq!(LanguageSetting::from_code("klingon"), None);
    let names: BTreeSet<&str> = Language::ALL.iter().map(|l| l.name()).collect();
    assert_eq!(names.len(), Language::ALL.len());
    assert_eq!(Language::ALL[0], Language::default());
}

fn test_catalog(source: &str) -> Catalog {
    Catalog::parse(source).unwrap()
}

#[test]
fn a_missing_message_falls_back_to_english_and_a_missing_key_shows_nothing() {
    let english = test_catalog(
        "greeting = \"Hello, {name}.\"\nonly-english = \"English\"\n\
         [more]\nphones = { one = \"{count} more iPhone\", other = \"{count} more iPhones\" }\n",
    );
    let russian = test_catalog(
        "greeting = \"Привет, {name}.\"\n[more]\nphones = { one = \"ещё {count} iPhone\", \
         few = \"ещё {count} iPhone\", many = \"ещё {count} iPhone\", other = \"ещё {count}\" }\n",
    );
    let catalogs = [(Language::Russian, &russian), (Language::English, &english)];
    let name = |name: &str| (name == "name").then(|| "Anna".to_owned());
    assert_eq!(
        render_from(catalogs, "greeting", None, &name),
        "Привет, Anna."
    );
    assert_eq!(
        render_from(catalogs, "only-english", None, &name),
        "English"
    );
    assert_eq!(render_from(catalogs, "no.such.key", None, &name), "");
    let count = |n: u64| move |arg: &str| (arg == "count").then(|| n.to_string());
    assert_eq!(
        render_from(catalogs, "more.phones", Some(21), &count(21)),
        "ещё 21 iPhone"
    );
    // A missing placeholder value is left out; no count is `other`.
    assert_eq!(
        render_from(catalogs, "greeting", None, &|_| None),
        "Привет, ."
    );
    assert_eq!(
        render_from(catalogs, "more.phones", None, &|_| None),
        "ещё "
    );
    // Without the form the number needs (`many` in French, for whole millions), `other`.
    let french = test_catalog("n = { one = \"{count} un\", other = \"{count} autres\" }\n");
    let catalogs = [(Language::French, &french), (Language::English, &english)];
    assert_eq!(
        render_from(catalogs, "n", Some(2_000_000), &count(2_000_000)),
        "2000000 autres"
    );
    assert_eq!(render_from(catalogs, "n", Some(0), &count(0)), "0 un");
}

#[test]
fn malformed_catalogs_are_refused() {
    for source in [
        "a = \"{unclosed\"",
        "a = \"lone }\"",
        "a = \"{Name}\"",
        "a = \"{}\"",
        "a = \"{two words}\"",
        "a = 3",
        "a = { one = \"x\" }\nb = { other = \"x\", lots = \"y\" }",
        "Upper = \"x\"",
        "same-as-english = \"key\"",
        "a = { other = 1 }",
    ] {
        assert!(Catalog::parse(source).is_err(), "{source}");
    }
    // A table without `other` is a group.
    let groups = test_catalog("[a.b]\nc = \"x\"\nd = { one = \"1\", other = \"{count}\" }");
    assert!(groups.messages.contains_key("a.b.c"));
    assert!(matches!(groups.messages["a.b.d"], Entry::Plural(_)));
}

#[test]
fn embedded_lookups_work_in_every_language() {
    for language in Language::ALL {
        let text = text(
            language,
            "settings.language.automatic-value",
            &[("language", Arg::from(Language::Japanese.name()))],
        );
        assert!(text.contains("日本語"), "{language:?}: {text}");
        assert_eq!(text_without_key(language), "");
    }
    let message = Message::new("settings.language.title");
    assert_eq!(Text::from(message).render(Language::English), "Language");
    assert_eq!(
        Text::plain("as it is").render(Language::Russian),
        "as it is"
    );
}

/// A name in a placeholder is shown as it is on a screen that draws `*starred*` parts in
/// semibold: a network named "Caf* *Free" stays that, where its asterisks would have started
/// a semibold part. The message's own semibold parts still are.
#[test]
fn a_placeholder_is_shown_as_it_is_in_rich_text() {
    let network = Text::from(
        Message::new("finding.own-network-failed.detail-network").with("network", "Caf* *Free"),
    );
    let rich = network.render_rich(Language::English);
    assert!(rich.contains("\u{201c}Caf** **Free\u{201d}"), "{rich}");
    assert!(
        network
            .render(Language::English)
            .contains("\u{201c}Caf* *Free\u{201d}")
    );
    let steps = Text::message("main.no-phone.detail").render_rich(Language::English);
    assert!(steps.contains("*Pair a new iPhone*"), "{steps}");
}

fn text_without_key(language: Language) -> String {
    text(language, "nothing.here", &[])
}

// ---- One message per line, and the other catalogs kept in line with English ----------

/// The lines of a catalog file: a message (its full key, and the text after `=`), or any
/// other line (a comment, a group header, a blank line, `same-as-english`).
enum Line<'a> {
    Message { key: String, line: &'a str },
    Other(&'a str),
}

fn lines(source: &str) -> Vec<Line<'_>> {
    let mut group = String::new();
    source
        .lines()
        .map(|line| {
            let trimmed = line.trim();
            if let Some(header) = trimmed.strip_prefix('[') {
                group = header.trim_end_matches(']').trim().to_owned();
                return Line::Other(line);
            }
            if trimmed.is_empty() || trimmed.starts_with('#') {
                return Line::Other(line);
            }
            let Some((key, _)) = trimmed.split_once('=') else {
                return Line::Other(line);
            };
            let key = key.trim();
            if key == SAME_AS_ENGLISH {
                return Line::Other(line);
            }
            let key = if group.is_empty() {
                key.to_owned()
            } else {
                format!("{group}.{key}")
            };
            Line::Message { key, line }
        })
        .collect()
}

#[test]
fn english_has_one_message_per_line() {
    let source = Language::English.source();
    let mut seen = BTreeSet::new();
    for line in lines(source) {
        if let Line::Message { key, line } = line {
            // The line alone is a whole TOML document with that one message.
            let alone = Catalog::parse(line.trim())
                .unwrap_or_else(|err| panic!("{key}: not one line ({err}): {line}"));
            assert_eq!(alone.messages.len(), 1, "{line}");
            seen.insert(key);
        }
    }
    let keys: BTreeSet<String> = english().messages.keys().cloned().collect();
    assert_eq!(seen, keys);
}

/// A TOML basic string.
fn quoted(text: &str) -> String {
    let mut out = String::from("\"");
    for c in text.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\t' => out.push_str("\\t"),
            c if c.is_control() => {
                let _ = write!(out, "\\u{:04X}", u32::from(c));
            }
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

/// `key`'s message for `language`: its translation if it has one, else English's text,
/// with the plural forms `language` uses.
fn synced_value(language: Language, theirs: Option<&Entry>, ours: &Entry) -> String {
    fn find(forms: &[(Plural, Pattern)], plural: Plural) -> Option<&Pattern> {
        forms.iter().find(|(p, _)| *p == plural).map(|(_, x)| x)
    }
    let source = |pattern: &Pattern| quoted(&pattern.source());
    match (ours, theirs) {
        (Entry::Simple(_), Some(Entry::Simple(pattern))) | (Entry::Simple(pattern), _) => {
            source(pattern)
        }
        (Entry::Plural(english), theirs) => {
            let theirs = match theirs {
                Some(Entry::Plural(forms)) => forms.as_slice(),
                _ => &[],
            };
            let (required, allowed) = language.plural_categories();
            let mut forms = Vec::new();
            for plural in Plural::ALL {
                let pattern = if required.contains(&plural) {
                    find(theirs, plural)
                        .or_else(|| find(english, plural))
                        .or_else(|| find(english, Plural::Other))
                } else if allowed.contains(&plural) {
                    find(theirs, plural)
                } else {
                    None
                };
                if let Some(pattern) = pattern {
                    forms.push(format!("{} = {}", plural.name(), source(pattern)));
                }
            }
            format!("{{ {} }}", forms.join(", "))
        }
    }
}

/// `language`'s catalog rewritten from English's lines: its header, its
/// `same-as-english`, then every line of `en.toml` with the message's translation (or the
/// English text, where it has none).
fn synced(language: Language) -> String {
    let theirs = Catalog::parse(language.source()).unwrap_or_default();
    let english = english();
    let mut out = format!(
        "# {} ({}): the words of the receiver's screens, translated from en.toml, whose\n\
         # header explains the format. This file is rewritten from en.toml when English\n\
         # changes (`sync_catalogs` in crates/carplay-ui/src/i18n/tests.rs), keeping the\n\
         # translations: the notes above the messages are en.toml's, and notes of your own\n\
         # here would not survive.\n\n",
        language.name(),
        language.code(),
    );
    let mut same: Vec<&String> = theirs
        .same_as_english
        .iter()
        .filter(|key| english.messages.contains_key(*key))
        .collect();
    same.sort();
    same.dedup();
    let _ = writeln!(
        out,
        "{SAME_AS_ENGLISH} = [{}]",
        same.iter()
            .map(|key| quoted(key))
            .collect::<Vec<_>>()
            .join(", ")
    );
    // Skip English's header (the comment block before the first blank line).
    let source = Language::English.source();
    let body = source.split_once("\n\n").map_or(source, |(_, body)| body);
    out.push('\n');
    for line in lines(body) {
        match line {
            Line::Other(line) => out.push_str(line),
            Line::Message { key, line } => {
                let ours = &english.messages[&key];
                let (name, _) = line.split_once('=').unwrap_or_default();
                let _ = write!(
                    out,
                    "{} = {}",
                    name.trim_end(),
                    synced_value(language, theirs.messages.get(&key), ours)
                );
            }
        }
        out.push('\n');
    }
    out
}

fn locales_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("locales")
}

/// Rewrites the other catalogs from `en.toml`: run after English changed.
#[test]
#[ignore = "rewrites locales/*.toml; run by hand after en.toml changed"]
fn sync_catalogs() {
    for language in others() {
        let path = locales_dir().join(format!("{}.toml", language.code()));
        std::fs::write(&path, synced(language)).unwrap();
    }
}

#[test]
fn the_other_catalogs_are_in_line_with_english() {
    for language in others() {
        assert!(
            synced(language) == language.source(),
            "locales/{}.toml differs from what en.toml makes of it; run \
             `cargo test -p carplay-ui --lib -- --ignored sync_catalogs`",
            language.code()
        );
    }
}

// ---- Keys in the sources ----------------------------------------------------------------

/// String literals in `source` that look like a catalog key in one of `groups`.
fn key_literals(source: &str, groups: &BTreeSet<&str>) -> Vec<String> {
    let looks_like_a_file = |text: &str| {
        text.rsplit_once('.').is_some_and(|(_, ext)| {
            ["toml", "rs", "md", "txt", "kt", "json", "sh", "ttf", "otf"].contains(&ext)
        })
    };
    // Without escaped quotes and quote characters, quotes delimit string literals.
    let cleaned = source
        .replace("\\\\", "")
        .replace("\\\"", "")
        .replace("'\"'", "");
    cleaned
        .split('"')
        .skip(1)
        .step_by(2)
        .filter(|text| {
            text.split_once('.').is_some_and(|(group, rest)| {
                groups.contains(group)
                    && !rest.is_empty()
                    && rest.chars().all(|c| {
                        c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-' || c == '.'
                    })
            }) && !looks_like_a_file(text)
        })
        .map(str::to_owned)
        .collect()
}

fn source_files(dir: &Path, out: &mut Vec<PathBuf>) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            source_files(&path, out);
        } else if path
            .extension()
            .is_some_and(|ext| ext == "rs" || ext == "kt")
        {
            out.push(path);
        }
    }
}

/// Whether `text` is shaped like a catalog key: lower-case words, digits and `-`, joined by
/// dots.
fn looks_like_a_key(text: &str) -> bool {
    text.contains('.')
        && text.split('.').all(|segment| {
            !segment.is_empty()
                && segment
                    .chars()
                    .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-')
        })
}

/// The string literals among a call's arguments, `rest` starting just after its `(`, up to
/// the `)` that closes it.
fn literals_in_call(rest: &str) -> Vec<String> {
    let mut depth = 1;
    let mut out = Vec::new();
    let mut chars = rest.chars();
    while let Some(c) = chars.next() {
        match c {
            '(' => depth += 1,
            ')' => {
                depth -= 1;
                if depth == 0 {
                    break;
                }
            }
            '"' => {
                let mut text = String::new();
                while let Some(c) = chars.next() {
                    match c {
                        '\\' => {
                            chars.next();
                        }
                        '"' => break,
                        c => text.push(c),
                    }
                }
                out.push(text);
            }
            _ => {}
        }
    }
    out
}

/// The keys Kotlin `source` names: the key-shaped string literals among the arguments of each
/// `Message(...)`, `words(...)` and `pick(...)` call, the ways the Android app names its
/// words (`Message.kt`, `ui/Words.kt`, `HomeModel.Device.pick`).
fn kotlin_keys(source: &str) -> Vec<String> {
    let mut keys = Vec::new();
    for call in ["Message(", "words(", "pick("] {
        let mut rest = source;
        while let Some(at) = rest.find(call) {
            // The call itself, not the end of a longer name.
            let part_of_a_name = rest[..at]
                .chars()
                .next_back()
                .is_some_and(|c| c.is_alphanumeric() || c == '_');
            rest = &rest[at + call.len()..];
            if !part_of_a_name {
                keys.extend(
                    literals_in_call(rest)
                        .into_iter()
                        .filter(|text| looks_like_a_key(text)),
                );
            }
        }
    }
    keys
}

#[test]
fn kotlin_keys_are_the_literals_of_its_calls() {
    let source = r#"
        Finding("x", Message("a.b", "phone" to name), Message(if (d.tv) "c.tv" else "c.car"))
        Text(words("d.e-f", "n" to f("g.h")))
        Message(d.pick("i.car", "i.tv"), "name" to listed)
        showMessage("not.this") // Message("...") in a comment
        val s = "j.k"
    "#;
    assert_eq!(
        kotlin_keys(source),
        [
            "a.b", "c.tv", "c.car", "i.car", "i.tv", "d.e-f", "g.h", "i.car", "i.tv"
        ]
    );
}

/// Every key the Android app's Kotlin names is in English's catalog, so none of its words
/// comes out empty: the generic check below sees only keys of the groups English has.
#[test]
fn the_android_app_names_only_keys_english_has() {
    let workspace = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let mut files = Vec::new();
    source_files(&workspace.join("android/app/src/main/java"), &mut files);
    files.retain(|file| file.extension().is_some_and(|ext| ext == "kt"));
    let mut named = BTreeSet::new();
    let mut unknown = BTreeMap::new();
    for file in &files {
        let source = std::fs::read_to_string(file).unwrap();
        for key in kotlin_keys(&source) {
            if !english().messages.contains_key(&key) {
                unknown
                    .entry(key.clone())
                    .or_insert_with(|| file.display().to_string());
            }
            named.insert(key);
        }
    }
    assert!(unknown.is_empty(), "keys English lacks: {unknown:#?}");
    assert!(
        named.len() >= 50,
        "only {} keys found in {} Kotlin files: do they still name them as kotlin_keys reads?",
        named.len(),
        files.len()
    );
}

/// Every key the Rust and Kotlin sources name is in English's catalog, and every English
/// message is used somewhere.
#[test]
fn the_sources_use_every_key_and_no_other() {
    let english = english();
    let groups: BTreeSet<&str> = english
        .messages
        .keys()
        .filter_map(|key| key.split('.').next())
        .collect();
    let crate_dir = Path::new(env!("CARGO_MANIFEST_DIR"));
    let workspace = crate_dir.join("../..");
    let mut files = Vec::new();
    for dir in [
        "crates/carplay-ui/src",
        "crates/carplay/src",
        "crates/carplay-android/src",
        "crates/carplay-media/src",
        "crates/carplay-media/examples",
        "android/app/src/main/java",
    ] {
        source_files(&workspace.join(dir), &mut files);
    }
    let mut used = BTreeSet::new();
    let mut unknown = BTreeMap::new();
    // Not these tests' own keys.
    files.retain(|file| !file.ends_with("i18n/tests.rs"));
    for file in &files {
        let source = std::fs::read_to_string(file).unwrap();
        for key in key_literals(&source, &groups) {
            if english.messages.contains_key(&key) {
                used.insert(key);
            } else {
                unknown
                    .entry(key)
                    .or_insert_with(|| file.display().to_string());
            }
        }
    }
    assert!(unknown.is_empty(), "keys English lacks: {unknown:#?}");
    let unused: Vec<&String> = english
        .messages
        .keys()
        .filter(|key| !used.contains(*key))
        .collect();
    assert!(unused.is_empty(), "messages nothing uses: {unused:?}");
}
