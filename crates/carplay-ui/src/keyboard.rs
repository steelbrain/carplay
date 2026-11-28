//! The on-screen keyboard for touch-only screens and TV remotes: letters with a one-shot
//! Shift, a digits and symbols page, Space, Delete and Done. Every key is a focusable
//! button, so a D-pad moves between keys and Enter types the focused one.

use egui::{Rect, Ui, UiBuilder, pos2, vec2};

use crate::theme::size;
use crate::widgets::{KeyIcon, Kind, Kit, Width, label_width};

/// What a key press asks for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum KeyPress {
    /// Type these characters.
    Text(String),
    /// Delete the last character.
    Delete,
    /// Finish editing.
    Done,
}

/// Which page of keys is showing, and Shift.
#[derive(Debug, Default)]
pub(crate) struct Keyboard {
    /// The next letter is upper case.
    pub shift: bool,
    /// Digits and symbols instead of letters.
    pub symbols: bool,
}

const LETTERS: [&str; 3] = ["qwertyuiop", "asdfghjkl", "zxcvbnm"];
const SYMBOLS: [&str; 3] = ["1234567890", "-_.,'&!?@", "()/:;#+"];
/// Gap between keys, in points.
const GAP: f32 = 8.0;
/// Widest a one-letter key gets, in points.
const MAX_KEY: f32 = 96.0;
/// Space each side of the Done key's label, where its label decides its width.
const DONE_PAD: f32 = 16.0;

impl Keyboard {
    /// The height of one key when the keyboard has `available` points: four rows of keys.
    pub fn key_height(available: f32) -> f32 {
        ((available - 3.0 * GAP) / 4.0).clamp(size::TARGET - 8.0, size::TARGET + 8.0)
    }

    /// Paints the keyboard in `rect` and returns the key pressed this frame. With
    /// `claim_focus`, the first key takes keyboard focus.
    pub fn show(
        &mut self,
        ui: &mut Ui,
        kit: &mut Kit,
        rect: Rect,
        claim_focus: bool,
    ) -> Option<KeyPress> {
        let key_h = Self::key_height(rect.height());
        let unit = ((rect.width() - 9.0 * GAP) / 10.0).min(MAX_KEY);
        let total_w = unit * 10.0 + GAP * 9.0;
        let left = rect.center().x - total_w / 2.0;
        let rows = if self.symbols { SYMBOLS } else { LETTERS };
        let mut pressed = None;
        let mut first = true;
        let wide = unit * 1.5 + GAP / 2.0;

        for (row_index, keys) in rows.iter().enumerate() {
            #[allow(clippy::cast_precision_loss)]
            let y = rect.top() + row_index as f32 * (key_h + GAP);
            let count = keys.chars().count();
            #[allow(clippy::cast_precision_loss)]
            let row_w = count as f32 * unit + (count.saturating_sub(1)) as f32 * GAP;
            let mut x = match row_index {
                2 => left + wide + GAP,
                _ => left + (total_w - row_w) / 2.0,
            };
            if row_index == 2 {
                let shift_rect = Rect::from_min_size(pos2(left, y), vec2(wide, key_h));
                if self.symbols {
                    // No Shift on the symbols page; keep the row's shape.
                } else {
                    let kind = if self.shift {
                        Kind::Selected
                    } else {
                        Kind::Secondary
                    };
                    let label = kit.t("keyboard.shift");
                    if icon_key(ui, kit, shift_rect, KeyIcon::Shift, &label, kind).clicked() {
                        self.shift = !self.shift;
                    }
                }
            }
            for ch in keys.chars() {
                let shown = if self.shift && !self.symbols {
                    ch.to_uppercase().collect::<String>()
                } else {
                    ch.to_string()
                };
                let r = Rect::from_min_size(pos2(x, y), vec2(unit, key_h));
                let response = key(ui, kit, r, &shown, Kind::Secondary);
                if first && claim_focus {
                    crate::home::give_focus(ui.ctx(), response.id);
                }
                first = false;
                if response.clicked() {
                    pressed = Some(KeyPress::Text(shown));
                    self.shift = false;
                }
                x += unit + GAP;
            }
            if row_index == 2 {
                let delete_rect =
                    Rect::from_min_size(pos2(left + total_w - wide, y), vec2(wide, key_h));
                let label = kit.t("keyboard.delete");
                let delete = KeyIcon::Delete;
                if icon_key(ui, kit, delete_rect, delete, &label, Kind::Secondary).clicked() {
                    pressed = Some(KeyPress::Delete);
                }
            }
        }

        let y = rect.top() + 3.0 * (key_h + GAP);
        let switch_rect = Rect::from_min_size(pos2(left, y), vec2(wide, key_h));
        let switch_label = if self.symbols { "ABC" } else { "123" };
        if key(ui, kit, switch_rect, switch_label, Kind::Secondary).clicked() {
            self.symbols = !self.symbols;
        }
        // Done as wide as its label needs (a narrow screen, a long word), from Space, which
        // keeps at least two keys' width.
        let done_label = kit.t("button.done");
        let done_w = (label_width(ui, &done_label) + 2.0 * DONE_PAD)
            .max(wide)
            .min(total_w - wide - 2.0 * GAP - 2.0 * unit);
        let done_rect = Rect::from_min_size(pos2(left + total_w - done_w, y), vec2(done_w, key_h));
        let space_rect = Rect::from_min_max(
            pos2(switch_rect.right() + GAP, y),
            pos2(done_rect.left() - GAP, y + key_h),
        );
        let label = kit.t("keyboard.space");
        if key(ui, kit, space_rect, &label, Kind::Secondary).clicked() {
            pressed = Some(KeyPress::Text(" ".to_owned()));
        }
        // A plain key: the edit page's one primary button is Done in its top bar, which is
        // there with this keyboard and without it.
        if key(ui, kit, done_rect, &done_label, Kind::Secondary).clicked() {
            pressed = Some(KeyPress::Done);
        }
        pressed
    }
}

fn key(ui: &mut Ui, kit: &mut Kit, rect: Rect, label: &str, kind: Kind) -> egui::Response {
    ui.scope_builder(UiBuilder::new().max_rect(rect), |ui| {
        kit.button_sized(
            ui,
            label,
            kind,
            Width::Exactly(rect.width()),
            rect.height(),
            true,
        )
    })
    .inner
}

/// Shift and Delete: a drawn symbol, as phone keyboards show them, where a word such as
/// "Delete" or "Удалить" does not fit a key of a portrait screen. Tests and screenshots know
/// it by `label`.
fn icon_key(
    ui: &mut Ui,
    kit: &mut Kit,
    rect: Rect,
    icon: KeyIcon,
    label: &str,
    kind: Kind,
) -> egui::Response {
    ui.scope_builder(UiBuilder::new().max_rect(rect), |ui| {
        kit.icon_key(ui, icon, label, kind, rect.width(), rect.height())
    })
    .inner
}

/// Applies a key press to `text`. Returns `true` on Done.
pub(crate) fn apply(text: &mut String, press: &KeyPress, limit: usize) -> bool {
    match press {
        KeyPress::Text(typed) => {
            if text.len() + typed.len() <= limit {
                text.push_str(typed);
            }
            false
        }
        KeyPress::Delete => {
            text.pop();
            false
        }
        KeyPress::Done => true,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keys_edit_the_end_of_the_text() {
        let mut text = "Ca".to_owned();
        assert!(!apply(&mut text, &KeyPress::Text("r".into()), 32));
        assert_eq!(text, "Car");
        apply(&mut text, &KeyPress::Delete, 32);
        assert_eq!(text, "Ca");
        let mut full = "x".repeat(32);
        apply(&mut full, &KeyPress::Text("y".into()), 32);
        assert_eq!(full.len(), 32);
        assert!(apply(&mut text, &KeyPress::Done, 32));
        let mut empty = String::new();
        apply(&mut empty, &KeyPress::Delete, 32);
        assert_eq!(empty, "");
    }
}
