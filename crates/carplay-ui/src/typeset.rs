//! What egui's text layout lacks for Chinese and Japanese (`docs/design/ui.md` 3.4): line
//! breaking that follows their rules, and their punctuation in their own font. Text without
//! Han or kana is laid out by egui as it is.
//!
//! egui breaks a line between any two Han or kana characters and before a Han or kana
//! character that follows a Latin one, so "CarPlay车载" can end up split, and a line may end
//! with an opening bracket. Here the lines of such text are broken before egui lays it out,
//! at the last place [`may_break`] allows (never inside "CarPlay车载") that leaves the line
//! no wider than the wrap width, measured on the text laid out in one line, and egui gets
//! them as separate lines. A run that does not fit at all (a long Latin word in a narrow
//! column) is broken where it has to, as egui would.
//!
//! IBM Plex Sans comes first in every font family, so it draws the curly quotes, the
//! ellipsis and the dashes even in Chinese and Japanese text, where they look narrow beside
//! the full-width Han and kana. There they are drawn with the CJK font
//! ([`punctuation_family`]).

use std::sync::Arc;

use egui::epaint::text::{ByteIndex, FontsView, Glyph, LayoutJob, LayoutSection, TextWrapping};
use egui::{Align, FontFamily, FontId, Galley};

use crate::theme::{punctuation_family, semibold};

/// Lays out `job`, with the line breaking and the punctuation font Chinese and Japanese
/// text needs.
pub(crate) fn layout(fonts: &mut FontsView<'_>, job: LayoutJob) -> Arc<Galley> {
    let job = prepare(fonts, job).0;
    fonts.layout_job(job)
}

/// `job` as [`layout`] hands it to egui, and whether a line had to break inside a run the
/// rules keep together (a word too long for the width).
pub(crate) fn prepare(fonts: &mut FontsView<'_>, job: LayoutJob) -> (LayoutJob, bool) {
    if !job.text.chars().any(is_cjk) {
        return (job, false);
    }
    let job = punctuation(fonts, job);
    if job.wrap.max_width.is_finite() && job.wrap.max_rows > 1 && !job.wrap.break_anywhere {
        break_lines(fonts, job)
    } else {
        (job, false)
    }
}

/// Han, kana, the full-width forms, and the CJK symbols and punctuation: text with any of
/// them is laid out by the rules here. A line may end after any of them but opening and
/// closing punctuation ([`may_break`]).
pub(crate) fn is_cjk(c: char) -> bool {
    matches!(
        u32::from(c),
        0x2E80..=0x2FDF // radicals
            | 0x3001..=0x303F // CJK symbols and punctuation (not the ideographic space)
            | 0x3040..=0x30FF // hiragana, katakana
            | 0x31F0..=0x31FF // katakana extensions
            | 0x3400..=0x4DBF // Han, extension A
            | 0x4E00..=0x9FFF // Han
            | 0xF900..=0xFAFF // Han, compatibility
            | 0xFF01..=0xFF60 // full-width forms
            | 0xFF61..=0xFF9F // half-width katakana and punctuation
            | 0x2_0000..=0x3_FFFF // Han, extensions B and later
    )
}

/// Never at the start of a line: closing brackets and quotes, the marks that end or split a
/// sentence, the ellipsis, small kana, the prolonged sound mark and iteration marks; and
/// the `>` between the steps of a path ("设置 > 通用"), which stays at the end of a line.
const NO_START: &str = "、。，．：；！？」』）】〉》〕］｝〙〗〟｠”’»…‥・ー～〜ゝゞヽヾ々〻\
                        ぁぃぅぇぉっゃゅょゎゕゖァィゥェォッャュョヮヵヶㇰㇱㇲㇳㇴㇵㇶㇷㇸㇹㇺㇻㇼㇽㇾㇿ\
                        ゠‐–％‰℃°,.:;!?)]}%>＞";

/// Never at the end of a line: opening brackets and quotes.
const NO_END: &str = "「『（【〈《〔［｛〘〖〝｟“‘«([{";

/// Whether a space here may end a line: not a no-break space.
fn is_space(c: char) -> bool {
    c.is_whitespace() && !matches!(c, '\u{a0}' | '\u{2007}' | '\u{202f}')
}

/// Full-width punctuation (`、`, `」`, `（`): it takes a CJK character's whole cell.
fn is_full_width(c: char) -> bool {
    matches!(u32::from(c), 0x3000..=0x303F | 0xFF00..=0xFFEF)
}

/// Whether a line may end between `a` and the `b` after it, in text with Chinese or
/// Japanese in it:
/// - never before a space (the line ends after it), before a [`NO_START`] character or
///   after a [`NO_END`] one;
/// - after a space, and after a Han or kana character;
/// - after closing punctuation before Han, kana or an opening bracket, and after full-width
///   closing punctuation before anything ("。iPhone");
/// - never between a Latin word and the Han or kana right after it ("CarPlay车载",
///   "iPhone上", "3分钟"), nor inside a run of Latin letters, digits and their punctuation
///   ("Wi-Fi", "2:41"): those break only at spaces, as in English. Before an opening
///   bracket other than ASCII ones, it may ("iPhone「设置」").
pub(crate) fn may_break(a: char, b: char) -> bool {
    if is_space(b) || NO_START.contains(b) || NO_END.contains(a) {
        return false;
    }
    if is_space(a) || (is_cjk(a) && !NO_START.contains(a)) {
        return true;
    }
    let opening = NO_END.contains(b);
    if NO_START.contains(a) {
        // Closing punctuation.
        return is_cjk(b) || opening || is_full_width(a);
    }
    // A Latin letter, digit or symbol.
    opening && !b.is_ascii()
}

/// Whether a line may end between `a` and `b` as far as punctuation goes, for a run that has
/// to be broken somewhere: not before closing punctuation or after opening punctuation.
fn punctuation_allows(a: char, b: char) -> bool {
    !(NO_START.contains(b) || NO_END.contains(a))
}

/// Names a line never breaks inside: CarPlay's Chinese name.
const WHOLE: &[&str] = &["CarPlay车载"];

/// For each place in `chars` (before character `i`), whether it is inside one of the
/// [`WHOLE`] names.
fn inside_names(chars: &[char]) -> Vec<bool> {
    let mut inside = vec![false; chars.len() + 1];
    for name in WHOLE {
        let name: Vec<char> = name.chars().collect();
        for (at, window) in chars.windows(name.len()).enumerate() {
            if window == name.as_slice() {
                inside[at + 1..at + name.len()].fill(true);
            }
        }
    }
    inside
}

/// Where the lines of one paragraph start (indices into `chars`, the first line's 0 left
/// out) so that each fits in `width`: `left` and `right` are each character's edges, laid
/// out in one line. A line ends at the last place [`may_break`] allows (and not inside a
/// [`WHOLE`] name) that fits, spaces at its end not counted; where none does, at the last
/// that fits and that the punctuation allows, else at the last that fits. Also returns
/// whether that happened.
pub(crate) fn line_starts(
    chars: &[char],
    left: &[f32],
    right: &[f32],
    width: f32,
) -> (Vec<usize>, bool) {
    let n = chars.len();
    let inside = inside_names(chars);
    let mut starts = Vec::new();
    let mut forced = false;
    let mut start = 0;
    while start < n {
        // The line from `start` to before `end`, without the spaces it ends with.
        let fits = |end: usize| {
            let mut last = end;
            while last > start + 1 && is_space(chars[last - 1]) {
                last -= 1;
            }
            right[last - 1] - left[start] <= width
        };
        if fits(n) {
            break;
        }
        let allowed = (start + 1..n)
            .rev()
            .find(|&end| !inside[end] && may_break(chars[end - 1], chars[end]) && fits(end));
        let end = allowed.unwrap_or_else(|| {
            forced = true;
            (start + 1..n)
                .rev()
                .find(|&end| punctuation_allows(chars[end - 1], chars[end]) && fits(end))
                .or_else(|| (start + 1..n).rev().find(|&end| fits(end)))
                .unwrap_or(start + 1)
        });
        starts.push(end);
        start = end;
    }
    (starts, forced)
}

/// Lines no wider than this less the wrap width: egui measures the lines again on their
/// own, and must not find one wider and break it a second time.
const SLACK: f32 = 1.0;

/// `job` with its lines broken by [`line_starts`]: a new line (`\n`) where each line starts,
/// in place of the spaces the line before ends with. Unchanged if egui laid the text out
/// other than one glyph per character.
fn break_lines(fonts: &mut FontsView<'_>, job: LayoutJob) -> (LayoutJob, bool) {
    let mut one_line = job.clone();
    one_line.wrap = TextWrapping::no_max_width();
    one_line.halign = Align::Min;
    one_line.justify = false;
    let galley = fonts.layout_job(one_line);
    let paragraphs: Vec<&str> = job.text.split('\n').collect();
    if galley.rows.len() != paragraphs.len() {
        return (job, false);
    }
    // Byte offsets in `job.text` where a line starts, and the spaces before each to drop.
    let mut breaks: Vec<(usize, usize)> = Vec::new();
    let mut forced = false;
    let mut offset = 0;
    for (paragraph, row) in paragraphs.iter().zip(&galley.rows) {
        let chars: Vec<(usize, char)> = paragraph.char_indices().collect();
        if row.glyphs.len() != chars.len()
            || row.glyphs.iter().zip(&chars).any(|(g, &(_, c))| g.chr != c)
        {
            return (job, false);
        }
        let only: Vec<char> = chars.iter().map(|&(_, c)| c).collect();
        let left: Vec<f32> = row.glyphs.iter().map(|g| g.pos.x).collect();
        let right: Vec<f32> = row.glyphs.iter().map(Glyph::max_x).collect();
        let (starts, cut) = line_starts(&only, &left, &right, job.wrap.max_width - SLACK);
        forced |= cut;
        for start in starts {
            let mut spaces = start;
            while spaces > 0 && is_space(only[spaces - 1]) {
                spaces -= 1;
            }
            breaks.push((offset + chars[spaces].0, offset + chars[start].0));
        }
        offset += paragraph.len() + 1;
    }
    if breaks.is_empty() {
        return (job, forced);
    }
    let mut out = LayoutJob {
        text: String::new(),
        sections: Vec::new(),
        ..job.clone()
    };
    let mut next = breaks.iter().peekable();
    for section in &job.sections {
        let range = byte_range(section);
        let mut piece = String::new();
        for (i, c) in job.text[range.clone()].char_indices() {
            let at = range.start + i;
            while next.peek().is_some_and(|&&(_, start)| start < at) {
                next.next();
            }
            match next.peek() {
                Some(&&(_, start)) if at == start => {
                    piece.push('\n');
                    piece.push(c);
                }
                Some(&&(drop, start)) if (drop..start).contains(&at) => {}
                _ => piece.push(c),
            }
        }
        push_section(&mut out, &piece, section, section.leading_space);
    }
    (out, forced)
}

/// Appends `text` to `job` in `like`'s format, as a section of its own (none if `text` is
/// empty), after `leading_space`.
fn push_section(job: &mut LayoutJob, text: &str, like: &LayoutSection, leading_space: f32) {
    if text.is_empty() {
        return;
    }
    let start = job.text.len();
    job.text.push_str(text);
    job.sections.push(LayoutSection {
        leading_space,
        byte_range: ByteIndex(start)..ByteIndex(job.text.len()),
        format: like.format.clone(),
    });
}

/// The quotes, the ellipsis and the dashes, which IBM Plex Sans has and draws in a Latin
/// shape: in Chinese and Japanese text the CJK font draws them.
const PUNCTUATION: &str = "‘’“”…‥—―";

/// `job` with each [`PUNCTUATION`] character drawn by the CJK font
/// ([`punctuation_family`]), but for an apostrophe inside a Latin word ("Anna’s"). Its line
/// height stays the regular font's, so the line it is on is no taller.
fn punctuation(fonts: &mut FontsView<'_>, job: LayoutJob) -> LayoutJob {
    let chars: Vec<(usize, char)> = job.text.char_indices().collect();
    let latin = |i: Option<usize>| {
        i.and_then(|i| chars.get(i))
            .is_some_and(|&(_, c)| c.is_alphanumeric() && !is_cjk(c))
    };
    let marked: Vec<usize> = (0..chars.len())
        .filter(|&i| {
            PUNCTUATION.contains(chars[i].1) && !(latin(i.checked_sub(1)) && latin(Some(i + 1)))
        })
        .map(|i| chars[i].0)
        .collect();
    if marked.is_empty() {
        return job;
    }
    let mut out = LayoutJob {
        text: String::new(),
        sections: Vec::new(),
        ..job.clone()
    };
    for section in &job.sections {
        let family = &section.format.font_id.family;
        let bold = *family == semibold();
        if !(bold || *family == FontFamily::Proportional) {
            push_section(
                &mut out,
                &job.text[byte_range(section)],
                section,
                section.leading_space,
            );
            continue;
        }
        let mut cjk = section.clone();
        cjk.format.font_id = FontId::new(section.format.font_id.size, punctuation_family(bold));
        cjk.format.line_height = Some(
            section
                .format
                .line_height
                .unwrap_or_else(|| fonts.row_height(&section.format.font_id)),
        );
        let range = byte_range(section);
        let mut run = range.start;
        let mut leading_space = section.leading_space;
        for (i, c) in job.text[range.clone()].char_indices() {
            let at = range.start + i;
            if marked.binary_search(&at).is_ok() {
                push_section(&mut out, &job.text[run..at], section, leading_space);
                if run < at {
                    leading_space = 0.0;
                }
                push_section(
                    &mut out,
                    &job.text[at..at + c.len_utf8()],
                    &cjk,
                    leading_space,
                );
                leading_space = 0.0;
                run = at + c.len_utf8();
            }
        }
        push_section(&mut out, &job.text[run..range.end], section, leading_space);
    }
    out
}

fn byte_range(section: &LayoutSection) -> std::ops::Range<usize> {
    section.byte_range.start.0..section.byte_range.end.0
}

/// Whether the rows of `galley` break only where the rules allow: at spaces, and in text
/// with Chinese or Japanese where [`may_break`] does. Not where a word was cut because it
/// was wider than the width.
pub(crate) fn breaks_cleanly(galley: &Galley) -> bool {
    let cjk = galley.text().chars().any(is_cjk);
    galley.rows.windows(2).all(|pair| {
        if pair[0].ends_with_newline {
            return true;
        }
        match (pair[0].glyphs.last(), pair[1].glyphs.first()) {
            (Some(a), Some(b)) => {
                is_space(a.chr) || is_space(b.chr) || (cjk && may_break(a.chr, b.chr))
            }
            _ => true,
        }
    })
}

#[cfg(test)]
pub(crate) mod tests;
