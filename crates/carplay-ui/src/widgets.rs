//! The controls and pieces the home screen uses, painted directly (`docs/design/ui.md`
//! 1.5): buttons, list rows, cards, the problem banner, numbered steps, the countdown ring
//! and a few line icons. Every control is at least [`size::MIN_TARGET`] points tall, takes
//! keyboard focus (arrow keys, Tab), shows a focus ring and is pressed with Enter or Space
//! as well as by touch or mouse.

use std::sync::Arc;

use egui::text::{LayoutJob, TextFormat, TextWrapping};
use egui::{
    Align, Color32, CornerRadius, FontFamily, FontId, Frame, Galley, Margin, Painter, Pos2, Rect,
    Response, Sense, Shape, Stroke, StrokeKind, Ui, pos2, vec2,
};

use crate::i18n::{self, Arg, Language};
use crate::theme::{Palette, language_family, semibold, size};
use crate::typeset;

/// How wide a button is.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) enum Width {
    /// As wide as its label needs, and at least this many points (buttons in a row the same
    /// width), but no wider than the space it is in: a label too long for that wraps.
    AtLeast(f32),
    /// Exactly this many points (keyboard keys): a label too long is drawn at 18 points,
    /// and wraps if that is still too long.
    Exactly(f32),
}

/// Space kept between a button's label and each of its sides: [`LABEL_PAD`] where the
/// button is as wide as its label needs, at least [`LABEL_PAD_MIN`] before the label wraps.
pub(crate) const LABEL_PAD: f32 = 28.0;
const LABEL_PAD_MIN: f32 = 8.0;

/// A button label that does not fit its button as it is: it was drawn smaller, or broken
/// inside a word, or it still sticks out. For the tests that every label fits in every
/// language.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Squeezed {
    /// The button's label (as in [`Target::label`]).
    pub label: String,
    /// How many points the label's longest line needs beyond the room in the button.
    pub over: f32,
    /// The label was drawn smaller than button text.
    pub smaller: bool,
    /// A word of the label was broken to make it fit.
    pub broken: bool,
}

/// How a button looks.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Kind {
    /// The main action: accent fill.
    Primary,
    /// Other actions: surface fill with an outline.
    Secondary,
    /// Confirms a destructive action.
    Danger,
    /// A choice that is currently on (accent fill, like `Primary`).
    Selected,
}

/// The drawn symbol of a keyboard key that shows no word ([`Kit::icon_key`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum KeyIcon {
    /// An outlined arrow pointing up.
    Shift,
    /// An outlined key shape pointing left, with a cross in it.
    Delete,
}

impl KeyIcon {
    /// Draws the symbol centred on `center`, `half` points from its centre to its top.
    fn paint(self, painter: &Painter, center: Pos2, half: f32, color: Color32) {
        let stroke = Stroke::new((half / 6.0).clamp(1.5, 2.0), color);
        let at = |x: f32, y: f32| center + vec2(x * half, y * half);
        match self {
            Self::Shift => {
                let outline = vec![
                    at(0.0, -1.0),
                    at(1.0, 0.0),
                    at(0.45, 0.0),
                    at(0.45, 1.0),
                    at(-0.45, 1.0),
                    at(-0.45, 0.0),
                    at(-1.0, 0.0),
                ];
                painter.add(Shape::closed_line(outline, stroke));
            }
            Self::Delete => {
                let outline = vec![
                    at(-1.3, 0.0),
                    at(-0.6, -0.8),
                    at(1.2, -0.8),
                    at(1.2, 0.8),
                    at(-0.6, 0.8),
                ];
                painter.add(Shape::closed_line(outline, stroke));
                let (cx, r) = (0.3, 0.35);
                painter.line_segment([at(cx - r, -r), at(cx + r, r)], stroke);
                painter.line_segment([at(cx - r, r), at(cx + r, -r)], stroke);
            }
        }
    }
}

/// What a row shows at its right end.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Trailing {
    Nothing,
    /// It opens a page.
    Chevron,
    /// It is the chosen option.
    Check,
}

/// A small line icon at a row's left end.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Icon {
    Phone,
}

/// One list row.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Row<'a> {
    pub title: &'a str,
    /// A line under the title: an explanation or a state.
    pub subtitle: Option<(&'a str, Color32)>,
    /// The current value, on the right.
    pub value: Option<&'a str>,
    pub trailing: Trailing,
    pub icon: Option<(Icon, Color32)>,
    pub height: f32,
    /// The language the title, the subtitle and the value are in, when it is not the
    /// screens' (a language's own name): they are drawn with its fonts.
    pub title_in: Option<Language>,
    pub subtitle_in: Option<Language>,
    pub value_in: Option<Language>,
}

impl<'a> Row<'a> {
    pub fn new(title: &'a str) -> Self {
        Self {
            title,
            subtitle: None,
            value: None,
            trailing: Trailing::Nothing,
            icon: None,
            height: size::TARGET,
            title_in: None,
            subtitle_in: None,
            value_in: None,
        }
    }

    /// The title is in `language`.
    pub fn title_in(mut self, language: Language) -> Self {
        self.title_in = Some(language);
        self
    }

    /// The subtitle is in `language`.
    pub fn subtitle_in(mut self, language: Language) -> Self {
        self.subtitle_in = Some(language);
        self
    }

    /// The value is in `language`.
    pub fn value_in(mut self, language: Language) -> Self {
        self.value_in = Some(language);
        self
    }

    pub fn subtitle(mut self, text: &'a str, color: Color32) -> Self {
        self.subtitle = Some((text, color));
        self
    }

    pub fn value(mut self, value: &'a str) -> Self {
        self.value = Some(value);
        self
    }

    pub fn trailing(mut self, trailing: Trailing) -> Self {
        self.trailing = trailing;
        self
    }

    pub fn icon(mut self, icon: Icon, color: Color32) -> Self {
        self.icon = Some((icon, color));
        self
    }

    pub fn height(mut self, height: f32) -> Self {
        self.height = height;
        self
    }
}

/// Where a step of the pairing guide is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum StepState {
    /// Not reached yet, or not known.
    Open,
    /// Happening now.
    Current,
    Done,
}

/// A control painted in a frame.
#[derive(Debug, Clone, PartialEq)]
pub struct Target {
    /// Its label (for icon buttons, what the icon means: "Settings").
    pub label: String,
    /// Where it is, in points.
    pub rect: Rect,
    /// It can be pressed (disabled buttons take no focus).
    pub enabled: bool,
    /// It is a primary button (accent fill): at most one per screen state.
    pub primary: bool,
}

/// Paints controls and remembers where each one is, by label, for this frame.
pub(crate) struct Kit {
    pub palette: Palette,
    /// The language of the screens.
    pub language: Language,
    /// Every control painted this frame, in order.
    pub targets: Vec<Target>,
    /// The widget id of each enabled control in `targets`, in order.
    pub ids: Vec<egui::Id>,
    /// The focused control, once it has been scrolled into view (kept from frame to frame
    /// while it has the focus).
    pub focus_shown: Option<egui::Id>,
    /// What this frame scrolled into view for a control that took the focus: its rect, or
    /// more (a problem's open details).
    pub shown_rect: Option<Rect>,
    /// Button labels that did not fit their buttons as they are, this frame.
    pub squeezed: Vec<Squeezed>,
}

impl Kit {
    pub fn new(palette: Palette, language: Language, focus_shown: Option<egui::Id>) -> Self {
        Self {
            palette,
            language,
            targets: Vec::new(),
            ids: Vec::new(),
            focus_shown,
            shown_rect: None,
            squeezed: Vec::new(),
        }
    }

    /// The message `key` in the screens' language.
    pub fn t(&self, key: &str) -> String {
        i18n::text(self.language, key, &[])
    }

    /// The message `key` in the screens' language, with `args` in its placeholders.
    pub fn t_with(&self, key: &str, args: &[(&str, Arg)]) -> String {
        i18n::text(self.language, key, args)
    }

    /// As [`t_with`](Self::t_with), for a paragraph or a step, whose `*starred*` parts are
    /// semibold ([`rich_job`]): the values (names) are shown as they are, asterisks and all.
    pub fn t_rich(&self, key: &str, args: &[(&str, Arg)]) -> String {
        let args: Vec<(&str, Arg)> = args
            .iter()
            .map(|(name, arg)| {
                let arg = match arg {
                    Arg::Text(text) => Arg::Text(literal(text)),
                    Arg::Number(n) => Arg::Number(*n),
                };
                (*name, arg)
            })
            .collect();
        i18n::text(self.language, key, &args)
    }

    fn note(&mut self, label: &str, response: &Response, enabled: bool) {
        if enabled {
            self.ids.push(response.id);
        }
        self.targets.push(Target {
            label: label.to_owned(),
            rect: response.rect,
            enabled,
            primary: false,
        });
        // A control that takes the focus scrolls into view, however the focus came. Not
        // `gained_focus`: egui moves the focus for arrow keys between frames, and counts
        // only a change within one.
        if response.has_focus() && self.focus_shown != Some(response.id) {
            self.focus_shown = Some(response.id);
            self.shown_rect = Some(response.rect);
            response.scroll_to_me(None);
        }
    }

    /// Records a scroll area that takes focus itself (it holds no control) as a control.
    pub fn focus_stop(&mut self, label: &str, response: &Response) {
        self.note(label, response, true);
    }

    /// The fill of a surface-coloured control in its current state.
    fn surface_fill(&self, response: &Response) -> Color32 {
        let p = self.palette;
        if response.is_pointer_button_down_on() {
            p.surface_pressed
        } else if response.hovered() || response.has_focus() {
            p.surface_hover
        } else {
            p.surface
        }
    }

    /// A button as wide as its label needs, and at least `min_width` points.
    pub fn button(
        &mut self,
        ui: &mut Ui,
        label: &str,
        kind: Kind,
        min_width: Option<f32>,
        enabled: bool,
    ) -> Response {
        let width = Width::AtLeast(min_width.unwrap_or(0.0));
        self.button_as(ui, label, label, kind, width, size::TARGET, enabled)
    }

    /// A button of a given width and height (keyboard keys, Fix in the banner).
    pub fn button_sized(
        &mut self,
        ui: &mut Ui,
        label: &str,
        kind: Kind,
        width: Width,
        height: f32,
        enabled: bool,
    ) -> Response {
        self.button_as(ui, label, label, kind, width, height, enabled)
    }

    /// A keyboard key that shows `icon` instead of a word (Shift, Delete: as phone keyboards
    /// draw them, and no word to fit in a narrow key), known to tests and screenshots as
    /// `label`, exactly `width` by `height`.
    pub(crate) fn icon_key(
        &mut self,
        ui: &mut Ui,
        icon: KeyIcon,
        label: &str,
        kind: Kind,
        width: f32,
        height: f32,
    ) -> Response {
        let response = self.button_as(ui, "", label, kind, Width::Exactly(width), height, true);
        if ui.is_rect_visible(response.rect) {
            let p = self.palette;
            let color = match kind {
                Kind::Primary | Kind::Selected => p.on_accent,
                Kind::Danger => p.on_danger,
                Kind::Secondary => p.text,
            };
            // The size of a capital letter of the key's text, at most.
            let half = (height * 0.2).clamp(5.0, 11.0);
            icon.paint(ui.painter(), response.rect.center(), half, color);
        }
        response
    }

    /// A button showing `text`, known to tests and screenshots as `label`, at least `height`
    /// points tall: taller for a label that wraps, unless its width is
    /// [`Width::Exactly`].
    #[allow(clippy::too_many_arguments)]
    pub fn button_as(
        &mut self,
        ui: &mut Ui,
        text: &str,
        label: &str,
        kind: Kind,
        width: Width,
        height: f32,
        enabled: bool,
    ) -> Response {
        let p = self.palette;
        let text_color = match (enabled, kind) {
            (false, _) => p.text_dim.gamma_multiply(0.7),
            (true, Kind::Primary | Kind::Selected) => p.on_accent,
            (true, Kind::Danger) => p.on_danger,
            (true, Kind::Secondary) => p.text,
        };
        let (width, grows) = match width {
            Width::AtLeast(min) => {
                // No wider than the space it is in (in a row of buttons that wraps, a button
                // too wide for what is left of a line starts the next), unless asked to be.
                let widest = ui.max_rect().width().max(min);
                (
                    button_width(ui, text).max(min).max(height).min(widest),
                    true,
                )
            }
            Width::Exactly(width) => (width, false),
        };
        let room = width - 2.0 * LABEL_PAD_MIN;
        let fit = fit_label(ui.painter(), text, text_color, room, !grows);
        if fit.squeezed() {
            self.squeezed.push(Squeezed {
                label: label.to_owned(),
                over: fit.over,
                smaller: fit.smaller,
                broken: fit.broken,
            });
        }
        let galley = fit.galley;
        let height = if grows {
            height.max(galley.size().y + 2.0 * LABEL_PAD_MIN)
        } else {
            height
        };
        let sense = if enabled {
            Sense::click()
        } else {
            Sense::hover()
        };
        let (rect, response) = ui.allocate_exact_size(vec2(width, height), sense);
        if ui.is_rect_visible(rect) {
            let down = response.is_pointer_button_down_on();
            let lit = (response.hovered() || response.has_focus()) && enabled;
            let painter = ui.painter();
            match (enabled, kind) {
                (true, Kind::Primary | Kind::Selected) => {
                    painter.rect_filled(rect, size::RADIUS, shade(p.accent, lit, down, p.dark));
                }
                (true, Kind::Danger) => {
                    painter.rect_filled(rect, size::RADIUS, shade(p.danger, lit, down, p.dark));
                }
                _ => {
                    let fill = if enabled {
                        self.surface_fill(&response)
                    } else {
                        p.surface.gamma_multiply(0.6)
                    };
                    painter.rect_filled(rect, size::RADIUS, fill);
                    painter.rect_stroke(
                        rect,
                        size::RADIUS,
                        Stroke::new(1.0, p.border),
                        StrokeKind::Inside,
                    );
                }
            }
            let text_pos = rect.center() - galley.rect.center().to_vec2();
            painter.galley(text_pos, galley, text_color);
            focus_ring(ui, &response, rect, size::RADIUS, p);
        }
        self.note(label, &response, enabled);
        if let Some(target) = self.targets.last_mut() {
            target.primary = enabled && kind == Kind::Primary;
        }
        response
    }

    /// A full-width list row (see [`Row`]). A title or value that does not fit ends in an
    /// ellipsis (a long name); an explanation wraps, and the row grows for it.
    pub fn row(&mut self, ui: &mut Ui, row: Row<'_>) -> Response {
        let p = self.palette;
        let width = ui.available_width();
        let painter = ui.painter().clone();
        let pad = size::PAD;
        // Across, from the row's left: the icon, the text, the value, the chevron or check.
        let left = pad + if row.icon.is_some() { 20.0 + 14.0 } else { 0.0 };
        let right = width
            - pad
            - match row.trailing {
                Trailing::Chevron => 24.0,
                Trailing::Check => 32.0,
                Trailing::Nothing => 0.0,
            };
        let family = |language: Option<Language>, bold: bool| match (language, bold) {
            (Some(language), bold) => language_family(language, bold),
            (None, true) => semibold(),
            (None, false) => FontFamily::Proportional,
        };
        let value = row.value.map(|value| {
            // The value keeps at most 45 % of the row.
            let max = (width * 0.45 - pad).max(40.0);
            one_line(
                &painter,
                value,
                FontId::new(size::BODY, family(row.value_in, false)),
                p.text_dim,
                max,
            )
        });
        let text_right = value
            .as_ref()
            .map_or(right, |g| right - g.size().x - size::SPACE);
        let limit = (text_right - left).max(40.0);
        let title = one_line(
            &painter,
            row.title,
            FontId::new(size::HEADING, family(row.title_in, true)),
            p.text,
            limit,
        );
        // An explanation too long for the room beside the value (a narrow screen) runs under
        // it too, and the value moves up to the title's line; one too long for that wraps.
        let mut value_up = false;
        let sub = row.subtitle.map(|(sub, color)| {
            let font = FontId::new(size::SMALL, family(row.subtitle_in, false));
            let mut galley = wrapped(&painter, sub, font.clone(), color, limit);
            if galley.rows.len() > 1 && value.is_some() {
                galley = wrapped(&painter, sub, font, color, (right - left).max(40.0));
                value_up = true;
            }
            (galley, color)
        });
        let total = title.size().y + sub.as_ref().map_or(0.0, |(g, _)| g.size().y);
        // Taller than asked for only for an explanation that wraps.
        let wraps = sub.as_ref().is_some_and(|(g, _)| g.rows.len() > 1);
        let height = if wraps {
            row.height.max(total + 2.0 * ROW_PAD_Y)
        } else {
            row.height
        };
        let (rect, response) = ui.allocate_exact_size(vec2(width, height), Sense::click());
        if ui.is_rect_visible(rect) {
            painter.rect_filled(rect, size::RADIUS, self.surface_fill(&response));
            painter.rect_stroke(
                rect,
                size::RADIUS,
                Stroke::new(1.0, p.border),
                StrokeKind::Inside,
            );
            if let Some((icon, color)) = row.icon {
                let center = pos2(rect.left() + pad + 10.0, rect.center().y);
                match icon {
                    Icon::Phone => phone_glyph(&painter, center, color),
                }
            }
            let edge = rect.right() - pad;
            match row.trailing {
                Trailing::Chevron => {
                    chevron_right(&painter, pos2(edge - 3.0, rect.center().y), 7.0, p.text_dim);
                }
                Trailing::Check => {
                    check_mark(&painter, pos2(edge - 10.0, rect.center().y), 10.0, p.accent);
                }
                Trailing::Nothing => {}
            }
            let (left, right) = (rect.left() + left, rect.left() + right);
            let mut y = rect.center().y - total / 2.0;
            let title_h = title.size().y;
            if let Some(galley) = value {
                let center = if value_up {
                    y + title_h / 2.0
                } else {
                    rect.center().y
                };
                let pos = pos2(right - galley.size().x, center - galley.size().y / 2.0);
                painter.galley(pos, galley, p.text_dim);
            }
            painter.galley(pos2(left, y), title, p.text);
            y += title_h;
            if let Some((galley, color)) = sub {
                painter.galley(pos2(left, y), galley, color);
            }
            focus_ring(ui, &response, rect, size::RADIUS, p);
        }
        self.note(row.title, &response, true);
        response
    }

    /// The first problem across the home page: a warning mark, `title` (wrapped if it needs
    /// more than a line) and up to two lines of `explanation` (the banner grows for them),
    /// "n more", and Fix on the right in the look `fix` gives, if any, or under the text on a
    /// narrow banner. The banner opens the problems page. Returns the banner's and Fix's
    /// responses.
    pub fn banner(
        &mut self,
        ui: &mut Ui,
        title: &str,
        explanation: &str,
        more: usize,
        fix: Option<Kind>,
    ) -> (Response, Option<Response>) {
        let p = self.palette;
        let width = ui.available_width();
        let painter = ui.painter().clone();
        let pad = size::PAD;
        let fix_label = self.t("button.fix");
        let fix_w = button_width(ui, &fix_label).max(104.0);
        // "n more" and a chevron: the banner opens the list.
        let more_galley = (more > 0).then(|| {
            painter.layout_no_wrap(
                self.t_with("problems.more", &[("count", Arg::from(more))]),
                FontId::new(size::SMALL, FontFamily::Proportional),
                p.text_dim,
            )
        });
        // Across: the mark, the text, Fix, "n more", the chevron. Where Fix would leave the
        // text too little room (a narrow screen, a long word for Fix), it goes under the text.
        let text_start = pad + 28.0 + 16.0;
        let ends = pad
            + 24.0
            + more_galley
                .as_ref()
                .map_or(0.0, |g| g.size().x + size::SPACE);
        let beside = width - text_start - ends - fix_w - size::SPACE;
        let fix_under = fix.is_some() && beside < BANNER_TEXT_MIN;
        let limit = if fix.is_some() && !fix_under {
            beside
        } else {
            (width - text_start - ends).max(60.0)
        };
        // A title too long for one line (a long translation, a narrow screen) wraps, and
        // leaves the explanation one line: three lines in all, as for a one-line title.
        let title_galley = wrapped(
            &painter,
            title,
            FontId::new(size::HEADING, semibold()),
            p.text,
            limit,
        );
        // Its `*starred*` words in semibold, as on the problems page.
        let sub_galley = (!explanation.is_empty()).then(|| {
            let mut job = rich_job(explanation, size::SMALL, p.text_dim, p.text, limit);
            job.wrap.max_rows = if title_galley.rows.len() > 1 { 1 } else { 2 };
            layout(&painter, job)
        });
        let text_h = title_galley.size().y + sub_galley.as_ref().map_or(0.0, |g| g.size().y);
        let total = if fix_under {
            text_h + size::GAP + size::MIN_TARGET
        } else {
            text_h
        };
        // As close to the text as a row's, once it needs a second line.
        let height = (size::TARGET + 12.0).max(total + 2.0 * size::GAP);
        let (rect, response) = ui.allocate_exact_size(vec2(width, height), Sense::click());
        painter.rect_filled(rect, size::RADIUS, self.surface_fill(&response));
        painter.rect_stroke(
            rect,
            size::RADIUS,
            Stroke::new(1.5, p.warning.gamma_multiply(0.7)),
            StrokeKind::Inside,
        );
        warning_mark(
            &painter,
            pos2(rect.left() + pad + 14.0, rect.center().y),
            14.0,
            p,
        );
        let mut right = rect.right() - pad;
        chevron_right(
            &painter,
            pos2(right - 3.0, rect.center().y),
            7.0,
            p.text_dim,
        );
        right -= 24.0;
        if let Some(galley) = more_galley {
            let pos = pos2(
                right - galley.size().x,
                rect.center().y - galley.size().y / 2.0,
            );
            right = pos.x - size::SPACE;
            painter.galley(pos, galley, p.text_dim);
        }
        let text_left = rect.left() + text_start;
        let top = rect.center().y - total / 2.0;
        let fix_rect = fix.map(|kind| {
            let min = if fix_under {
                pos2(text_left, top + text_h + size::GAP)
            } else {
                pos2(right - fix_w, rect.center().y - size::MIN_TARGET / 2.0)
            };
            (
                Rect::from_min_size(min, vec2(fix_w, size::MIN_TARGET)),
                kind,
            )
        });
        let mut y = top;
        let title_h = title_galley.size().y;
        painter.galley(pos2(text_left, y), title_galley, p.text);
        y += title_h;
        if let Some(galley) = sub_galley {
            painter.galley(pos2(text_left, y), galley, p.text_dim);
        }
        focus_ring(ui, &response, rect, size::RADIUS, p);
        self.note(title, &response, true);
        // In a child that leaves the layout alone: a scope would move what follows the banner
        // up to just below Fix, into the banner's lower half.
        let fix_response = fix_rect.map(|(fix_rect, kind)| {
            let mut child = ui.new_child(egui::UiBuilder::new().max_rect(fix_rect));
            self.button_sized(
                &mut child,
                &fix_label,
                kind,
                Width::Exactly(fix_w),
                size::MIN_TARGET,
                true,
            )
        });
        // egui's arrow navigation never moves between Fix and the banner around it (from
        // either, the other is in no direction), so with no other control nearby a D-pad could
        // not reach Fix: Right goes from the banner to Fix, Left back (also with Fix under
        // the text).
        if let Some(fix) = &fix_response {
            let (right, left) = ui.input(|i| {
                (
                    i.key_pressed(egui::Key::ArrowRight),
                    i.key_pressed(egui::Key::ArrowLeft),
                )
            });
            if right && response.has_focus() {
                crate::home::give_focus(ui.ctx(), fix.id);
            } else if left && fix.has_focus() {
                crate::home::give_focus(ui.ctx(), response.id);
            }
        }
        (response, fix_response)
    }

    /// The settings button: a gear, with the word "Settings" unless `compact`.
    pub fn settings_button(&mut self, ui: &mut Ui, compact: bool) -> Response {
        let p = self.palette;
        let label = self.t("settings.title");
        let galley = (!compact).then(|| {
            ui.painter().layout_no_wrap(
                label.clone(),
                FontId::new(size::BUTTON, semibold()),
                p.text,
            )
        });
        let width = galley
            .as_ref()
            .map_or(size::TARGET, |g| g.size().x + 24.0 + 26.0 + 12.0 + 24.0);
        let (rect, response) = ui.allocate_exact_size(vec2(width, size::TARGET), Sense::click());
        if ui.is_rect_visible(rect) {
            let painter = ui.painter();
            let fill = self.surface_fill(&response);
            painter.rect_filled(rect, size::RADIUS, fill);
            painter.rect_stroke(
                rect,
                size::RADIUS,
                Stroke::new(1.0, p.border),
                StrokeKind::Inside,
            );
            match galley {
                Some(galley) => {
                    gear(
                        painter,
                        pos2(rect.left() + 24.0 + 13.0, rect.center().y),
                        13.0,
                        p.text,
                        fill,
                    );
                    let pos = pos2(
                        rect.left() + 24.0 + 26.0 + 12.0,
                        rect.center().y - galley.size().y / 2.0,
                    );
                    painter.galley(pos, galley, p.text);
                }
                None => gear(painter, rect.center(), 16.0, p.text, fill),
            }
            focus_ring(ui, &response, rect, size::RADIUS, p);
        }
        self.note(&label, &response, true);
        response
    }

    /// "Back" with a left chevron.
    pub fn back_button(&mut self, ui: &mut Ui) -> Response {
        let p = self.palette;
        let font = FontId::new(size::BUTTON, semibold());
        let label = self.t("button.back");
        let galley = ui.painter().layout_no_wrap(label.clone(), font, p.text);
        let width = galley.size().x + 64.0;
        let (rect, response) = ui.allocate_exact_size(vec2(width, size::TARGET), Sense::click());
        if ui.is_rect_visible(rect) {
            let painter = ui.painter();
            painter.rect_filled(rect, size::RADIUS, self.surface_fill(&response));
            painter.rect_stroke(
                rect,
                size::RADIUS,
                Stroke::new(1.0, p.border),
                StrokeKind::Inside,
            );
            chevron_left(
                painter,
                pos2(rect.left() + 22.0, rect.center().y),
                8.0,
                p.text,
            );
            let pos = pos2(rect.left() + 40.0, rect.center().y - galley.size().y / 2.0);
            painter.galley(pos, galley, p.text);
            focus_ring(ui, &response, rect, size::RADIUS, p);
        }
        self.note(&label, &response, true);
        response
    }
}

/// Lighter while hovered or focused, darker while pressed (the other way round in
/// daylight).
fn shade(color: Color32, lit: bool, down: bool, dark: bool) -> Color32 {
    let toward = if dark { Color32::WHITE } else { Color32::BLACK };
    if down {
        color.gamma_multiply(0.82)
    } else if lit {
        color.lerp_to_gamma(toward, 0.12)
    } else {
        color
    }
}

/// A 3-point ring 3 points outside a control that has keyboard focus.
pub(crate) fn focus_ring(ui: &Ui, response: &Response, rect: Rect, radius: u8, p: Palette) {
    if response.has_focus() {
        ui.painter().rect_stroke(
            rect.expand(3.0),
            CornerRadius::same(radius + 3),
            Stroke::new(3.0, p.focus),
            StrokeKind::Outside,
        );
    }
}

/// `text` on one line, cut with an ellipsis to `max_width`.
pub(crate) fn one_line(
    painter: &Painter,
    text: &str,
    font: FontId,
    color: Color32,
    max_width: f32,
) -> Arc<Galley> {
    let mut job = LayoutJob::simple_singleline(text.to_owned(), font, color);
    job.wrap = TextWrapping::truncate_at_width(max_width);
    layout(painter, job)
}

/// Lays out `job`, with the line breaking and the punctuation font Chinese and Japanese
/// need ([`typeset`]).
pub(crate) fn layout(painter: &Painter, job: LayoutJob) -> Arc<Galley> {
    painter.fonts_mut(|fonts| typeset::layout(fonts, job))
}

/// `text` wrapped at `width`.
pub(crate) fn wrapped(
    painter: &Painter,
    text: &str,
    font: FontId,
    color: Color32,
    width: f32,
) -> Arc<Galley> {
    layout(
        painter,
        LayoutJob::simple(text.to_owned(), font, color, width),
    )
}

/// A button label laid out to fit in some room across ([`fit_label`]).
struct FitLabel {
    galley: Arc<Galley>,
    /// How far its longest line still goes past the room.
    over: f32,
    /// It is smaller than button text.
    smaller: bool,
    /// A word of it is broken across lines.
    broken: bool,
}

impl FitLabel {
    fn squeezed(&self) -> bool {
        self.over > 0.5 || self.smaller || self.broken
    }
}

/// `text` as a button label in `room` points across: on one line if it fits; else, if it
/// may be `smaller` (a key, which cannot grow), at 18 points if that fits; else wrapped at
/// `room`, each line centred.
fn fit_label(painter: &Painter, text: &str, color: Color32, room: f32, smaller: bool) -> FitLabel {
    let job = |font_size: f32, wrap: f32| {
        let font = FontId::new(font_size, semibold());
        let mut job = LayoutJob::simple(text.to_owned(), font, color, wrap);
        job.halign = Align::Center;
        job
    };
    let fits = |galley: Arc<Galley>, smaller: bool| {
        (galley.size().x <= room).then_some(FitLabel {
            galley,
            over: 0.0,
            smaller,
            broken: false,
        })
    };
    if let Some(fit) = fits(layout(painter, job(size::BUTTON, f32::INFINITY)), false) {
        return fit;
    }
    let font_size = if smaller {
        if let Some(fit) = fits(layout(painter, job(size::SMALL, f32::INFINITY)), true) {
            return fit;
        }
        size::SMALL
    } else {
        size::BUTTON
    };
    let (job, forced) = painter.fonts_mut(|fonts| typeset::prepare(fonts, job(font_size, room)));
    let galley = painter.layout_job(job);
    FitLabel {
        over: (galley.size().x - room).max(0.0),
        smaller: font_size < size::BUTTON,
        broken: forced || !typeset::breaks_cleanly(&galley),
        galley,
    }
}

/// `text` with `*starred*` parts in semibold and `strong` colour, the rest in `color`. `**`
/// is an asterisk (see [`literal`]).
pub(crate) fn rich_job(
    text: &str,
    size: f32,
    color: Color32,
    strong: Color32,
    wrap_width: f32,
) -> LayoutJob {
    let format = |bold: bool| TextFormat {
        font_id: FontId::new(
            size,
            if bold {
                semibold()
            } else {
                FontFamily::Proportional
            },
        ),
        color: if bold { strong } else { color },
        ..TextFormat::default()
    };
    let mut job = LayoutJob::default();
    let mut bold = false;
    let mut part = String::new();
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        if c != '*' || chars.next_if_eq(&'*').is_some() {
            part.push(c);
            continue;
        }
        if !part.is_empty() {
            job.append(&part, 0.0, format(bold));
            part.clear();
        }
        bold = !bold;
    }
    if !part.is_empty() {
        job.append(&part, 0.0, format(bold));
    }
    job.wrap.max_width = wrap_width;
    job.halign = Align::Min;
    job
}

/// `text` (a name) for a paragraph or a step, shown as it is: each `*` doubled, so that none
/// starts a semibold part ([`rich_job`]).
pub(crate) fn literal(text: &str) -> String {
    text.replace('*', "**")
}

/// A paragraph in the running layout, wrapped at the available width (`*starred*` parts in
/// semibold, see [`rich_job`]).
pub(crate) fn paragraph(ui: &mut Ui, text: &str, size: f32, color: Color32, strong: Color32) {
    let job = rich_job(text, size, color, strong, ui.available_width());
    let galley = layout(ui.painter(), job);
    let (rect, _) = ui.allocate_exact_size(galley.size(), Sense::hover());
    ui.painter().galley(rect.min, galley, color);
}

/// Text in the running layout, wrapped at the available width.
pub(crate) fn text(ui: &mut Ui, text: &str, size: f32, color: Color32, bold: bool) {
    let family = if bold {
        semibold()
    } else {
        FontFamily::Proportional
    };
    let galley = wrapped(
        ui.painter(),
        text,
        FontId::new(size, family),
        color,
        ui.available_width(),
    );
    let (rect, _) = ui.allocate_exact_size(galley.size(), Sense::hover());
    ui.painter().galley(rect.min, galley, color);
}

/// Text placed in a rect, left-aligned and vertically centred, cut to one line.
pub(crate) fn text_in(ui: &Ui, rect: Rect, text: &str, size: f32, color: Color32, bold: bool) {
    let family = if bold {
        semibold()
    } else {
        FontFamily::Proportional
    };
    let galley = one_line(
        ui.painter(),
        text,
        FontId::new(size, family),
        color,
        rect.width(),
    );
    let pos = pos2(rect.left(), rect.center().y - galley.size().y / 2.0);
    ui.painter().with_clip_rect(rect).galley(pos, galley, color);
}

/// A page title placed in `rect`, left-aligned and vertically centred: at the title size if
/// it fits on one line, else at the heading size, on two lines if it has to.
pub(crate) fn page_title(ui: &Ui, rect: Rect, text: &str, color: Color32) {
    let painter = ui.painter();
    let galley = [size::TITLE, size::HEADING]
        .into_iter()
        .map(|font_size| {
            one_line(
                painter,
                text,
                FontId::new(font_size, semibold()),
                color,
                rect.width(),
            )
        })
        .find(|galley| !galley.elided)
        .unwrap_or_else(|| {
            let font = FontId::new(size::HEADING, semibold());
            let mut job = LayoutJob::simple(text.to_owned(), font, color, rect.width());
            job.wrap.max_rows = 2;
            layout(painter, job)
        });
    let pos = pos2(rect.left(), rect.center().y - galley.size().y / 2.0);
    painter.galley(pos, galley, color);
}

/// A card: surface fill, outline, rounded, padded; `add` fills it.
pub(crate) fn card<R>(ui: &mut Ui, p: Palette, add: impl FnOnce(&mut Ui) -> R) -> R {
    Frame::NONE
        .fill(p.surface)
        .stroke(Stroke::new(1.0, p.border))
        .corner_radius(size::CARD_RADIUS)
        .inner_margin(Margin::same(20))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            add(ui)
        })
        .inner
}

/// One step of the pairing guide: a numbered circle and the step's text (`*starred*` parts
/// in semibold).
pub(crate) fn step(ui: &mut Ui, p: Palette, number: u32, text: &str, state: StepState) {
    let circle = 30.0;
    let gap = 14.0;
    let width = ui.available_width();
    let (color, strong) = match state {
        StepState::Done => (p.text_dim, p.text_dim),
        StepState::Open | StepState::Current => (p.text, p.text),
    };
    let font_size = size::BODY;
    let job = rich_job(text, font_size, color, strong, width - circle - gap);
    let galley = layout(ui.painter(), job);
    let first_line = galley.rows.first().map_or(galley.size().y, |r| r.height());
    let height = galley.size().y.max(circle);
    let (rect, _) = ui.allocate_exact_size(vec2(width, height), Sense::hover());
    let painter = ui.painter();
    let center = pos2(
        rect.left() + circle / 2.0,
        rect.top() + first_line.max(circle) / 2.0,
    );
    match state {
        StepState::Open => {
            painter.circle_stroke(center, circle / 2.0 - 1.0, Stroke::new(2.0, p.border));
            number_in(painter, center, number, p.text_dim);
        }
        StepState::Current => {
            painter.circle_filled(center, circle / 2.0, p.accent);
            number_in(painter, center, number, p.on_accent);
        }
        StepState::Done => {
            painter.circle_filled(center, circle / 2.0, p.accent.gamma_multiply(0.25));
            check_mark(painter, center, 7.0, p.accent);
        }
    }
    let text_top = rect.top() + (first_line.max(circle) - first_line) / 2.0;
    painter.galley(pos2(rect.left() + circle + gap, text_top), galley, color);
}

fn number_in(painter: &Painter, center: Pos2, number: u32, color: Color32) {
    let galley = painter.layout_no_wrap(
        number.to_string(),
        FontId::new(size::SMALL, semibold()),
        color,
    );
    painter.galley(center - galley.size() / 2.0, galley, color);
}

/// The pairing countdown: a ring whose accent arc is the `fraction` of time left, with
/// `label` in the middle.
pub(crate) fn countdown(
    painter: &Painter,
    center: Pos2,
    radius: f32,
    fraction: f32,
    label: &str,
    p: Palette,
) {
    let stroke = 6.0;
    painter.circle_stroke(center, radius, Stroke::new(stroke, p.border));
    let fraction = fraction.clamp(0.0, 1.0);
    if fraction > 0.0 {
        // Clockwise from twelve o'clock, one point per 3 degrees.
        #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
        let steps = ((fraction * 120.0).ceil() as usize).max(2);
        #[allow(clippy::cast_precision_loss)]
        let points: Vec<Pos2> = (0..=steps)
            .map(|i| {
                let angle = -std::f32::consts::FRAC_PI_2
                    + fraction * std::f32::consts::TAU * i as f32 / steps as f32;
                center + vec2(angle.cos(), angle.sin()) * radius
            })
            .collect();
        painter.add(Shape::line(points, Stroke::new(stroke, p.accent)));
    }
    let galley = painter.layout_no_wrap(
        label.to_owned(),
        FontId::new(size::HEADING, semibold()),
        p.text,
    );
    painter.galley(center - galley.size() / 2.0, galley, p.text);
}

/// A problem mark: an amber disc with "!".
pub(crate) fn warning_mark(painter: &Painter, center: Pos2, radius: f32, p: Palette) {
    painter.circle_filled(center, radius, p.warning);
    let w = radius * 0.18;
    painter.rect_filled(
        Rect::from_min_max(
            pos2(center.x - w, center.y - radius * 0.55),
            pos2(center.x + w, center.y + radius * 0.15),
        ),
        CornerRadius::same(2),
        p.on_warning,
    );
    painter.circle_filled(
        pos2(center.x, center.y + radius * 0.42),
        w * 1.1,
        p.on_warning,
    );
}

/// A check mark centred on `center`, `half` points to each side.
pub(crate) fn check_mark(painter: &Painter, center: Pos2, half: f32, color: Color32) {
    painter.add(Shape::line(
        vec![
            pos2(center.x - half, center.y),
            pos2(center.x - half * 0.3, center.y + half * 0.7),
            pos2(center.x + half, center.y - half * 0.7),
        ],
        Stroke::new(2.5, color),
    ));
}

/// A phone outline, 14 x 22 points.
fn phone_glyph(painter: &Painter, center: Pos2, color: Color32) {
    let body = Rect::from_center_size(center, vec2(14.0, 22.0));
    painter.rect_stroke(body, 3.0, Stroke::new(2.0, color), StrokeKind::Inside);
    painter.rect_filled(
        Rect::from_center_size(pos2(center.x, body.bottom() - 3.5), vec2(4.0, 1.5)),
        0.5,
        color,
    );
}

fn chevron_right(painter: &Painter, tip: Pos2, half: f32, color: Color32) {
    painter.add(Shape::line(
        vec![
            pos2(tip.x - half * 0.6, tip.y - half),
            tip,
            pos2(tip.x - half * 0.6, tip.y + half),
        ],
        Stroke::new(2.5, color),
    ));
}

fn chevron_left(painter: &Painter, tip: Pos2, half: f32, color: Color32) {
    painter.add(Shape::line(
        vec![
            pos2(tip.x + half * 0.6, tip.y - half),
            tip,
            pos2(tip.x + half * 0.6, tip.y + half),
        ],
        Stroke::new(2.5, color),
    ));
}

/// A gear: a ring with eight teeth around a hole of the background colour.
fn gear(painter: &Painter, center: Pos2, radius: f32, color: Color32, hole: Color32) {
    let body = radius * 0.78;
    painter.circle_filled(center, body, color);
    let teeth = 8;
    for i in 0..teeth {
        #[allow(clippy::cast_precision_loss)]
        let angle = i as f32 * std::f32::consts::TAU / teeth as f32;
        let (sin, cos) = angle.sin_cos();
        let along = vec2(cos, sin);
        let across = vec2(-sin, cos);
        let half_width = radius * 0.2;
        let inner = center + along * (body - 1.0);
        let outer = center + along * radius;
        painter.add(Shape::convex_polygon(
            vec![
                inner - across * half_width,
                outer - across * half_width * 0.8,
                outer + across * half_width * 0.8,
                inner + across * half_width,
            ],
            color,
            Stroke::NONE,
        ));
    }
    painter.circle_filled(center, radius * 0.36, hole);
}

/// The width of a button with the label `text` on one line, [`LABEL_PAD`] each side of it.
pub(crate) fn button_width(ui: &Ui, text: &str) -> f32 {
    label_width(ui, text) + 2.0 * LABEL_PAD
}

/// The width of the button label `text` on one line.
pub(crate) fn label_width(ui: &Ui, text: &str) -> f32 {
    let job = LayoutJob::simple_singleline(
        text.to_owned(),
        FontId::new(size::BUTTON, semibold()),
        Color32::WHITE,
    );
    layout(ui.painter(), job).size().x
}

/// The least room the banner leaves its text with Fix beside it: with less, Fix goes under
/// the text.
const BANNER_TEXT_MIN: f32 = 240.0;

/// Space above and below the text of a row whose explanation wraps.
const ROW_PAD_Y: f32 = 10.0;
