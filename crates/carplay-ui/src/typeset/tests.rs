//! The line breaking and the punctuation font, measured with the embedded fonts on the
//! Chinese and Japanese catalogs' own messages.

use egui::{Color32, Context, RawInput};

use super::*;
use crate::i18n::{Language, Piece, catalog};
use crate::theme::{fonts as font_set, size};
use crate::widgets::rich_job;

/// A context with the fonts of screens in `language`, ready to lay out text.
fn context(language: Language) -> Context {
    let ctx = Context::default();
    ctx.set_fonts(font_set(language));
    ctx.run_pass(RawInput::default(), |_| {})
        .drop_without_applying_deltas();
    ctx
}

/// `text` (with `*starred*` parts in semibold) laid out `width` points wide at `font_size`:
/// by [`layout`], or by egui alone.
fn lay_out(ctx: &Context, text: &str, font_size: f32, width: f32, ours: bool) -> Arc<Galley> {
    let job = rich_job(text, font_size, Color32::WHITE, Color32::WHITE, width);
    ctx.fonts_mut(|fonts| {
        if ours {
            layout(fonts, job)
        } else {
            fonts.layout_job(job)
        }
    })
}

fn lines(galley: &Galley) -> Vec<String> {
    galley.rows.iter().map(|row| row.text()).collect()
}

/// Never at the start of a line (the rules asked for, written out here on their own).
const CLOSING: &str = "\u{3002}\u{3001}\u{ff0c}\u{ff0e}\u{ff01}\u{ff1f}\u{ff1a}\u{ff1b}\
                       \u{300d}\u{300f}\u{ff09}\u{3011}\u{3009}\u{300b}\u{201d}\u{2019}\u{2026}";
/// Never at the end of a line.
const OPENING: &str = "\u{300c}\u{300e}\u{ff08}\u{3010}\u{3008}\u{300a}\u{201c}\u{2018}";

fn han_or_kana(c: char) -> bool {
    matches!(u32::from(c), 0x3040..=0x30FF | 0x3400..=0x4DBF | 0x4E00..=0x9FFF)
}

fn latin(c: char) -> bool {
    c.is_alphanumeric() && !is_cjk(c)
}

/// Each place `galley`'s lines break a rule: a line that starts with closing punctuation or
/// ends with opening punctuation, a Latin word split from the Han or kana right after it
/// ("CarPlay|车载") or split itself, and a line wider than `width`.
pub(crate) fn faults(galley: &Galley, width: f32) -> Vec<String> {
    let mut found = Vec::new();
    for row in &galley.rows {
        if row.size.x > width + 0.5 {
            found.push(format!("{:?} is {} wide", row.text(), row.size.x));
        }
    }
    for pair in galley.rows.windows(2) {
        let (before, after) = (pair[0].text(), pair[1].text());
        let trimmed = before.trim_end();
        let (Some(a), Some(b)) = (trimmed.chars().last(), after.chars().next()) else {
            continue;
        };
        if pair[0].ends_with_newline {
            continue;
        }
        let at = format!("{before:?} | {after:?}");
        if CLOSING.contains(b) {
            found.push(format!("starts with {b}: {at}"));
        }
        if OPENING.contains(a) {
            found.push(format!("ends with {a}: {at}"));
        }
        // At a space, a line may break between any two words.
        if trimmed.len() == before.len() {
            if trimmed.ends_with("CarPlay车") && after.starts_with('载') {
                found.push(format!("CarPlay车载 split: {at}"));
            }
            if latin(a) && han_or_kana(b) {
                found.push(format!("Latin split from {b}: {at}"));
            }
            if latin(a) && latin(b) {
                found.push(format!("word split: {at}"));
            }
        }
    }
    found
}

/// Every text of `language`'s catalog with Han or kana in it, by key, its placeholders
/// filled in as on screen.
fn messages(language: Language) -> Vec<(String, String)> {
    let mut all: Vec<(String, String)> = catalog(language)
        .messages
        .iter()
        .flat_map(|(key, entry)| {
            entry.patterns().into_iter().map(move |pattern| {
                let text: String = pattern
                    .0
                    .iter()
                    .map(|piece| match piece {
                        Piece::Literal(text) => text.clone(),
                        Piece::Arg(name) => match name.as_str() {
                            "count" | "seconds" => "30".to_owned(),
                            "width" | "height" => "1280".to_owned(),
                            "phone" => "Anna\u{2019}s iPhone".to_owned(),
                            _ => "CarPlay".to_owned(),
                        },
                    })
                    .collect();
                (key.clone(), text)
            })
        })
        .filter(|(_, text)| text.chars().any(han_or_kana))
        .collect();
    all.sort();
    all
}

#[test]
fn a_line_breaks_only_where_chinese_and_japanese_allow() {
    for (a, b, allowed) in [
        // Between Han and kana, and after them.
        ('车', '载', true),
        ('の', 'i', true),
        ('在', 'i', true),
        ('は', '「', true),
        // Not between a Latin word and the Han or kana after it, nor inside it.
        ('y', '车', false),
        ('e', '上', false),
        ('0', '个', false),
        ('a', 'y', false),
        ('i', '-', false),
        ('-', 'F', false),
        ('2', ':', false),
        (':', '4', false),
        // Closing punctuation never starts a line, opening never ends one.
        ('载', '\u{3002}', false),
        ('y', '\u{300d}', false),
        ('y', '\u{201d}', false),
        ('\u{300c}', 'C', false),
        ('\u{201c}', 'C', false),
        ('\u{ff08}', '设', false),
        ('载', '\u{2026}', false),
        ('\u{2026}', '\u{2026}', false),
        ('\u{300d}', '\u{3002}', false),
        // After closing punctuation: before Han, kana and opening punctuation, and after a
        // full-width mark before anything.
        ('\u{3002}', '下', true),
        ('\u{201d}', '会', true),
        ('\u{300d}', '\u{300c}', true),
        ('\u{ff0c}', 'C', true),
        // An apostrophe in a Latin name stays in it.
        ('n', '\u{2019}', false),
        ('\u{2019}', 's', false),
        // Spaces: after, never before; the path separator stays at the end of a line.
        (' ', 'C', true),
        ('e', ' ', false),
        (' ', '>', false),
        ('>', ' ', false),
        ('a', '\u{a0}', false),
        ('\u{a0}', 'b', false),
        // An opening bracket after a Latin word may start a line, an ASCII one may not.
        ('e', '\u{300c}', true),
        ('f', '(', false),
    ] {
        assert_eq!(may_break(a, b), allowed, "{a:?} {b:?}");
    }
}

/// `text` broken into lines of at most `width` characters, each one wide.
fn break_evenly(text: &str, width: f32) -> (Vec<String>, bool) {
    let chars: Vec<char> = text.chars().collect();
    #[allow(clippy::cast_precision_loss)]
    let left: Vec<f32> = (0..chars.len()).map(|i| i as f32).collect();
    let right: Vec<f32> = left.iter().map(|x| x + 1.0).collect();
    let (starts, forced) = line_starts(&chars, &left, &right, width);
    let mut lines = Vec::new();
    let mut from = 0;
    for start in starts.into_iter().chain([chars.len()]) {
        lines.push(
            chars[from..start]
                .iter()
                .collect::<String>()
                .trim_end()
                .to_owned(),
        );
        from = start;
    }
    (lines, forced)
}

#[test]
fn lines_end_at_the_last_break_that_fits() {
    // "CarPlay车载" stays whole: the first line ends before it, though "正在启动CarPlay车" fits.
    assert_eq!(
        break_evenly("正在启动CarPlay车载的无线局域网", 12.0),
        (
            vec![
                "正在启动".into(),
                "CarPlay车载的无线".into(),
                "局域网".into()
            ],
            false
        )
    );
    // 「 goes to the next line with what it opens, 」 stays with what it closes.
    assert_eq!(
        break_evenly("方法は「詳細」に表示されます。", 4.0),
        (
            vec![
                "方法は".into(),
                "「詳細」".into(),
                "に表示さ".into(),
                "れます。".into()
            ],
            false
        )
    );
    // At a space, which goes; the path separator stays at the end of the line.
    assert_eq!(
        break_evenly("设置 > 蓝牙", 4.0),
        (vec!["设置 >".into(), "蓝牙".into()], false)
    );
    // A run longer than the line breaks where it has to.
    assert_eq!(
        break_evenly("CarPlay车载。", 5.0),
        (vec!["CarPl".into(), "ay车载。".into()], true)
    );
    assert_eq!(break_evenly("短い", 5.0), (vec!["短い".into()], false));
    assert_eq!(break_evenly("", 5.0), (vec![String::new()], false));
}

/// Messages from the catalogs at widths where egui alone breaks the rules: a Latin word
/// split from the Han after it, an opening bracket at the end of a line.
#[test]
fn catalog_text_that_egui_breaks_badly_breaks_well() {
    let cases = [
        // zh-Hans status.starting-own-wifi, settings.restart-note-carplay.
        (
            Language::ChineseSimplified,
            "正在启动CarPlay车载的无线局域网",
            size::SMALL,
            133.0,
        ),
        (
            Language::ChineseSimplified,
            "存储后会重新启动无线局域网和蓝牙，CarPlay车载将断开连接。",
            size::BODY,
            120.0,
        ),
        // ja finding.ap-program.detail, main.ready.timed.
        (
            Language::Japanese,
            "CarPlay専用のWi-Fiネットワークを実行するのに必要です。インストール方法は「詳細」に表示されます。",
            size::SMALL,
            120.0,
        ),
        (
            Language::Japanese,
            "近くのiPhoneは、時間切れになるまで「CarPlay」を検出できます。",
            size::SMALL,
            120.0,
        ),
    ];
    for (language, text, font_size, width) in cases {
        let ctx = context(language);
        let egui = lay_out(&ctx, text, font_size, width, false);
        assert!(
            !faults(&egui, width).is_empty(),
            "egui now breaks {text:?} well at {width}: {:?}",
            lines(&egui)
        );
        let ours = lay_out(&ctx, text, font_size, width, true);
        assert_eq!(
            faults(&ours, width),
            Vec::<String>::new(),
            "{:?}",
            lines(&ours)
        );
        // Every character is still there, in order.
        let shown: String = lines(&ours).concat();
        assert_eq!(shown.replace(' ', ""), text.replace(' ', ""));
    }
}

/// Every Chinese and Japanese message, at every width from below the narrowest column the
/// screens give text to the widest, in running text's two sizes.
#[test]
fn every_chinese_and_japanese_message_breaks_well_at_every_width() {
    let mut found = Vec::new();
    for language in [Language::ChineseSimplified, Language::Japanese] {
        let ctx = context(language);
        for (key, text) in messages(language) {
            for font_size in [size::SMALL, size::BODY] {
                for w in (160..=720).step_by(6) {
                    #[allow(clippy::cast_precision_loss)]
                    let width = w as f32;
                    let galley = lay_out(&ctx, &text, font_size, width, true);
                    for fault in faults(&galley, width) {
                        found.push(format!(
                            "{} {key} at {w} ({font_size}): {fault}",
                            language.code()
                        ));
                    }
                }
            }
        }
    }
    assert!(found.is_empty(), "{}", found.join("\n"));
}

#[test]
fn chinese_and_japanese_quotes_take_the_cjk_font() {
    // On Chinese screens: the CJK font's full-width quotes, on a line no taller; an
    // apostrophe in a Latin name stays in IBM Plex Sans.
    let quote_width = |language: Language, text: &str| {
        let ctx = context(language);
        let galley = lay_out(&ctx, text, size::SMALL, f32::INFINITY, true);
        let row = &galley.rows[0];
        let width = |c: char| {
            row.glyphs
                .iter()
                .find(|g| g.chr == c)
                .map(|g| g.advance_width)
                .unwrap()
        };
        (width('\u{201c}'), width('\u{2019}'), galley.size().y)
    };
    let text = "可以找到\u{201c}Anna\u{2019}s iPhone\u{201d}。";
    let (cjk, apostrophe, height) = quote_width(Language::ChineseSimplified, text);
    let (plex, plex_apostrophe, plex_height) = quote_width(Language::English, text);
    assert!(cjk > plex * 1.5, "{cjk} {plex}");
    assert!((apostrophe - plex_apostrophe).abs() < 0.01);
    assert!(
        (height - plex_height).abs() < 0.01,
        "{height} {plex_height}"
    );
    // Text with no Han or kana is left alone.
    let ctx = context(Language::ChineseSimplified);
    let job = rich_job(
        "Tap \u{201c}CarPlay\u{201d}",
        18.0,
        Color32::WHITE,
        Color32::WHITE,
        300.0,
    );
    let (prepared, _) = ctx.fonts_mut(|fonts| prepare(fonts, job.clone()));
    assert_eq!(prepared, job);
}
