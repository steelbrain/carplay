//! The home screen: its pages, navigation between them, and the actions they produce. The
//! look and the words follow `docs/design/ui.md`.

use std::collections::HashMap;
use std::sync::Arc;

use egui::text::LayoutJob;
use egui::{
    Align, Context, Event, FontFamily, FontId, Frame, Id, Key, Layout, Margin, Rect, ScrollArea,
    Sense, TouchPhase, Ui, UiBuilder, pos2, vec2,
};

use crate::background;
use crate::fonts::SystemFonts;
use crate::i18n::{Arg, Language, LanguageSetting, Message};
use crate::keyboard::{self, Keyboard};
use crate::model::{
    Connection, Device, Finding, HomeAction, HomeModel, MAX_NAME_BYTES, PairedPhone, SCREEN_SIZES,
    ScreenSize, Settings, name_problem,
};
use crate::theme::{self, Palette, semibold, size};
use crate::widgets::{
    Icon, Kind, Kit, Row, Squeezed, StepState, Target, Trailing, Width, button_width, card,
    countdown, focus_ring, one_line, page_title, paragraph, step, text, text_in, warning_mark,
};

/// A page of the home screen.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Page {
    /// Status, the main action, paired iPhones and problems.
    Home,
    /// Name and screen size.
    Settings,
    /// Editing one text setting.
    Edit(TextField),
    /// Choosing the screen size.
    ScreenSize,
    /// Choosing the language.
    Language,
    /// One paired iPhone, with Forget. Holds its Bluetooth address.
    Phone(String),
    /// Every problem, each with its action and details.
    Problems,
}

/// A text setting.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TextField {
    /// [`Settings::name`].
    Name,
}

impl TextField {
    /// Why `value` cannot be saved in this field, or `None` if it can.
    fn problem(self, value: &str) -> Option<Message> {
        match self {
            Self::Name => name_problem(value),
        }
    }
}

/// Id of the text field on the edit page.
const EDIT_ID: &str = "carplay-ui-edit";
/// Marks a context whose fonts and style are installed, and for which appearance.
const STYLE_ID: &str = "carplay-ui-style";
/// Salt of the focus ids of scroll areas that take focus themselves.
const SCROLL_ID: &str = "carplay-ui-scroll";

/// A scroll area as the last frame left it.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
struct Scrolled {
    /// How far down it can scroll: its content's height less its own, 0 when it fits.
    max: f32,
    /// How far down it is scrolled.
    offset: f32,
    /// It holds a control that takes focus (which scrolls itself into view).
    controls: bool,
}

/// Settings being edited on the settings pages.
#[derive(Debug)]
struct Draft {
    /// The model's settings it started from, or last followed.
    from: Settings,
    /// Those settings with the user's changes.
    edited: Settings,
}

/// The home screen. Keep one per window and call [`HomeUi::show`] every frame.
#[derive(Debug)]
#[allow(clippy::struct_excessive_bools)] // Independent flags of one screen.
pub struct HomeUi {
    page: Page,
    /// Settings being edited; taken from the model when the settings page opens.
    draft: Option<Draft>,
    /// The text setting being edited.
    edit: Option<String>,
    keyboard: Keyboard,
    /// A key that types (a letter or digit) has been pressed: there is a physical keyboard,
    /// so text fields take typing directly and the on-screen keyboard stays hidden.
    physical_keyboard: bool,
    /// The user moves with keys (arrows, Tab) rather than touch.
    keyboard_nav: bool,
    /// Give keyboard focus to the page's main control when it is drawn.
    focus_primary: bool,
    /// The page this frame draws (the page may change part way through a frame; controls
    /// of the old page drawn after that must not take the next page's focus).
    drawing: Page,
    /// The Forget confirmation is showing.
    confirm_forget: bool,
    /// Problems whose technical details are open, by id.
    details: Vec<String>,
    /// The problem whose details were just opened: they scroll into view when first drawn.
    reveal: Option<String>,
    /// The screen in pixels, to mark the matching screen size.
    screen_px: (u32, u32),
    /// Controls painted in the last frame, by label.
    targets: Vec<Target>,
    /// Button labels that did not fit their buttons as they are in the last frame.
    squeezed: Vec<Squeezed>,
    /// The focused control, once scrolled into view ([`Kit::focus_shown`]).
    focus_shown: Option<Id>,
    /// Each scroll area the last frame drew, as it left it, by id salt.
    scrolls: HashMap<&'static str, Scrolled>,
    /// `scrolls` from the frame before, which this frame's scroll areas start from.
    scrolled_before: HashMap<&'static str, Scrolled>,
    /// Fonts for the scripts IBM Plex Sans lacks, if the platform offers them.
    fonts: Option<Arc<SystemFonts>>,
}

impl Default for HomeUi {
    fn default() -> Self {
        Self::new()
    }
}

impl HomeUi {
    /// A home screen on its main page.
    pub fn new() -> Self {
        Self {
            page: Page::Home,
            draft: None,
            edit: None,
            keyboard: Keyboard::default(),
            physical_keyboard: false,
            keyboard_nav: false,
            focus_primary: false,
            drawing: Page::Home,
            confirm_forget: false,
            details: Vec::new(),
            reveal: None,
            screen_px: (0, 0),
            targets: Vec::new(),
            squeezed: Vec::new(),
            focus_shown: None,
            scrolls: HashMap::new(),
            scrolled_before: HashMap::new(),
            fonts: None,
        }
    }

    /// The page showing.
    pub fn page(&self) -> &Page {
        &self.page
    }

    /// Opens a page, as if the user had navigated there (settings drafts start from the
    /// model shown next).
    pub fn set_page(&mut self, page: Page) {
        if !matches!(
            page,
            Page::Settings | Page::Edit(_) | Page::ScreenSize | Page::Language
        ) {
            self.draft = None;
        }
        if !matches!(page, Page::Edit(_)) {
            self.edit = None;
        }
        self.go(page);
    }

    /// Back to the main page, dropping unsaved edits. Call it when CarPlay takes the screen.
    pub fn reset(&mut self) {
        self.set_page(Page::Home);
    }

    /// Whether a text field takes typing from a physical keyboard now (the platform may
    /// turn on text input, e.g. `SDL_StartTextInput`).
    pub fn wants_text_input(&self) -> bool {
        matches!(self.page, Page::Edit(_)) && self.physical_keyboard
    }

    /// Pretends a physical keyboard was used (or not): text fields then take typing
    /// directly instead of showing the on-screen keyboard, until the field is tapped.
    pub fn set_physical_keyboard(&mut self, present: bool) {
        self.physical_keyboard = present;
    }

    /// Lets text IBM Plex Sans cannot show (a Japanese, Hebrew or Arabic name) fall back to
    /// the fonts installed on this system, read only once such text is on screen
    /// ([`SystemFonts`]). Call it before the first [`show`](Self::show); each new context
    /// (a new GL surface) gets the same fonts.
    pub fn set_system_fonts(&mut self, fonts: SystemFonts) {
        self.fonts = Some(Arc::new(fonts));
    }

    /// Opens the technical details of the problem with this id, as if its Details button
    /// had been pressed (for screenshots and tests).
    pub fn open_details(&mut self, id: &str) {
        if !self.details.iter().any(|open| open == id) {
            self.details.push(id.to_owned());
        }
    }

    /// Every control painted in the last frame: its label and where it is, in points.
    /// For tests and screenshots.
    pub fn targets(&self) -> &[Target] {
        &self.targets
    }

    /// Paints the home screen for `model` over the whole of `ctx`'s screen and returns what
    /// the user asked for in this frame.
    ///
    /// Call it inside [`Context::run_pass`] (not `run_ui`: it uses the root `Ui`). The first
    /// call installs the font (IBM Plex Sans) and the style; a change of
    /// [`HomeModel::dark`] restyles.
    pub fn show(&mut self, ctx: &Context, model: &HomeModel) -> Vec<HomeAction> {
        let language = model.language();
        install(ctx, model.dark, language, self.fonts.as_ref());
        // A held Enter or Space (a remote's OK) presses once, as a tap does: its repeats
        // would press whatever takes the focus next, such as the confirmation the press
        // opened or the next page's main control. A held Escape (Back) goes back once: its
        // repeats would leave the page it went back to as well, on to CarPlay.
        ctx.input_mut(|i| {
            i.events.retain(|event| {
                !matches!(
                    event,
                    Event::Key {
                        key: Key::Enter | Key::Space | Key::Escape,
                        repeat: true,
                        ..
                    }
                )
            });
        });
        self.read_input(ctx);
        self.check_page(model);
        let mut actions = Vec::new();
        if ctx.input(|i| i.key_pressed(Key::Escape)) {
            self.back(model, &mut actions);
        }
        let page = self.page.clone();
        self.drawing = page.clone();
        let offered = self.focus_primary;
        self.scrolled_before = std::mem::take(&mut self.scrolls);
        let mut kit = Kit::new(Palette::for_dark(model.dark), language, self.focus_shown);
        ctx.root_ui(|ui| {
            let screen = ui.max_rect();
            let ppp = ui.ctx().pixels_per_point();
            #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
            {
                self.screen_px = (
                    (screen.width() * ppp).round() as u32,
                    (screen.height() * ppp).round() as u32,
                );
            }
            ui.painter().add(background::shape(screen, &kit.palette));
            let area = screen.shrink2(theme::insets(screen.size()));
            let widest = if page == Page::Home {
                size::HOME_COLUMN
            } else {
                size::COLUMN
            };
            ui.scope_builder(
                UiBuilder::new()
                    .max_rect(centered(area, widest))
                    .layout(Layout::top_down(Align::Min)),
                |ui| {
                    ui.spacing_mut().item_spacing = vec2(size::GAP, size::GAP);
                    match page.clone() {
                        Page::Home => self.home(ui, &mut kit, model, &mut actions),
                        Page::Settings => self.settings(ui, &mut kit, model, &mut actions),
                        Page::Edit(field) => self.edit_page(ui, &mut kit, model, field),
                        Page::ScreenSize => self.screen_size(ui, &mut kit, model),
                        Page::Language => self.language(ui, &mut kit, model),
                        Page::Phone(address) => {
                            self.phone(ui, &mut kit, model, &address, &mut actions);
                        }
                        Page::Problems => self.problems(ui, &mut kit, model, &mut actions),
                    }
                },
            );
        });
        // Nothing on the page took the focus it was offered: the first control takes it
        // (unless the page changed, or a press asked for it while the page was drawn, e.g.
        // "Forget this iPhone" for its confirmation: the main control drawn next gets it).
        if offered && self.focus_primary && self.page == page {
            self.focus_primary = false;
            if let Some(&id) = kit.ids.first() {
                give_focus(ctx, id);
            }
        }
        self.targets = kit.targets;
        self.squeezed = kit.squeezed;
        // Forgotten once it lost the focus, so it scrolls into view again when it is back.
        self.focus_shown = kit
            .focus_shown
            .filter(|&id| ctx.memory(|m| m.has_focus(id)));
        actions
    }

    fn go(&mut self, page: Page) {
        if page != self.page {
            self.confirm_forget = false;
            self.page = page;
        }
        if self.keyboard_nav {
            self.focus_primary = true;
        }
    }

    /// Escape: up one level; on the main page with CarPlay behind it, back to CarPlay.
    fn back(&mut self, model: &HomeModel, actions: &mut Vec<HomeAction>) {
        match self.page {
            Page::Home => {
                if matches!(
                    model.connection,
                    Connection::CarPlay {
                        in_front: false,
                        ..
                    }
                ) {
                    actions.push(HomeAction::ReturnToCarPlay);
                }
            }
            Page::Settings | Page::Phone(_) | Page::Problems => self.set_page(Page::Home),
            Page::Edit(_) | Page::ScreenSize | Page::Language => self.set_page(Page::Settings),
        }
    }

    /// Leaves pages whose subject is gone (a forgotten phone, fixed problems), and once the
    /// receiver has stopped, the pages whose actions nothing would carry out (only Quit is
    /// left; the problems stay readable).
    fn check_page(&mut self, model: &HomeModel) {
        let stopped = model.connection == Connection::Stopped;
        let gone = match &self.page {
            Page::Phone(address) => stopped || !model.phones.iter().any(|p| &p.address == address),
            Page::Problems => model.findings.is_empty(),
            Page::ScreenSize => stopped || model.settings.screen.is_none(),
            Page::Settings | Page::Edit(_) | Page::Language => stopped,
            Page::Home => false,
        };
        if gone {
            self.set_page(Page::Home);
        }
    }

    fn read_input(&mut self, ctx: &Context) {
        let mut moved = false;
        let mut nav = false;
        let mut typed = false;
        let mut pointer = false;
        ctx.input(|input| {
            for event in &input.events {
                match event {
                    Event::Key {
                        key, pressed: true, ..
                    } => match key {
                        Key::ArrowUp
                        | Key::ArrowDown
                        | Key::ArrowLeft
                        | Key::ArrowRight
                        | Key::Tab => {
                            nav = true;
                            moved = true;
                        }
                        Key::Enter | Key::Space => nav = true,
                        other => {
                            let name = other.name();
                            typed |=
                                name.len() == 1 && name.chars().all(|c| c.is_ascii_alphanumeric());
                        }
                    },
                    // Not the space that SDL and Android send with Space: Space presses,
                    // as a remote's OK does.
                    Event::Text(text) => typed |= !text.trim().is_empty(),
                    Event::PointerButton { pressed: true, .. }
                    | Event::Touch {
                        phase: TouchPhase::Start,
                        ..
                    } => pointer = true,
                    _ => {}
                }
            }
        });
        if pointer {
            self.keyboard_nav = false;
        }
        if nav {
            self.keyboard_nav = true;
            if moved && ctx.memory(|m| m.focused().is_none()) {
                self.focus_primary = true;
            }
        }
        if typed && !self.physical_keyboard {
            self.physical_keyboard = true;
            // The typed text reaches the field on this frame.
            if matches!(self.page, Page::Edit(_)) {
                ctx.memory_mut(|m| m.request_focus(Id::unique(EDIT_ID)));
            }
        }
    }

    /// A vertical scroll area over the rest of `ui`, filled by `add`.
    ///
    /// A knob or the arrow keys can scroll it even when it holds no control, as Android
    /// Automotive does for rotary controllers: when its content did not fit in the last
    /// frame and nothing in it takes focus, the area itself takes focus (with the focus
    /// ring), and each turn (Down or Tab, Up or Shift+Tab) scrolls it half its height. Past
    /// its end the turn moves the focus on. Controls inside scroll into view when they take
    /// focus ([`Kit`]); the first one also shows what is above it up to the area's top, and
    /// the last one what is below it to the end, as far as the view allows. The mouse wheel
    /// and dragging scroll it as any scroll area.
    fn scroll<R>(
        &mut self,
        ui: &mut Ui,
        kit: &mut Kit,
        salt: &'static str,
        add: impl FnOnce(&mut Self, &mut Ui, &mut Kit) -> R,
    ) -> R {
        let last = self.scrolled_before.get(salt).copied().unwrap_or_default();
        let view = ui.available_rect_before_wrap();
        // Not animated: a control scrolled into view (or details opened) is there on the
        // next frame, as nothing on these screens moves by itself (`docs/design/ui.md` 1.7).
        let mut area = ScrollArea::vertical()
            .id_salt(salt)
            .auto_shrink([false, false])
            .animated(false);
        let mut stop = None;
        if last.max > 0.5 && !last.controls {
            let id = Id::unique(SCROLL_ID).with(salt);
            let ctx = ui.ctx().clone();
            // Before the area registers for focus, so a turn it takes never moves the focus.
            if ctx.memory(|m| m.has_focus(id))
                && let Some(offset) = turn(&ctx, last, (view.height() / 2.0).max(size::TARGET))
            {
                area = area.vertical_scroll_offset(offset);
            }
            let response = ui.interact(view, id, Sense::focusable_noninteractive());
            kit.focus_stop(&format!("Scroll {salt}"), &response);
            stop = Some(response);
        }
        let before = kit.ids.len();
        let targets_before = kit.targets.len();
        let shown_before = kit.focus_shown;
        let output = area.show(ui, |ui| {
            let top = ui.min_rect().top();
            let inner = add(self, ui, kit);
            // Text before the first control or after the last one (a problem's title above
            // its buttons, a problem with no buttons at the end) has no control of its own to
            // bring it into view with keys: those controls bring it along when they take the
            // focus, as far as the view allows. The target never outgrows the view (less
            // the spacing egui keeps at its edges), so the control itself stays in view.
            if kit.focus_shown != shown_before
                && let (Some(id), Some(shown)) = (kit.focus_shown, kit.shown_rect)
            {
                let ids = &kit.ids[before..];
                let reach = view.height() - 2.0 * size::SPACE;
                let mut target = shown;
                if ids.first() == Some(&id) {
                    target.min.y = top.max(shown.max.y - reach).min(shown.min.y);
                } else if ids.last() == Some(&id) {
                    // From the control above it, so the text between them stays in view.
                    let above = kit.targets[targets_before..]
                        .iter()
                        .rev()
                        .map(|t| t.rect.bottom())
                        .find(|&y| y <= shown.top())
                        .unwrap_or(top);
                    target.min.y = above.max(shown.max.y - reach).min(shown.min.y);
                    let bottom = ui.min_rect().bottom();
                    target.max.y = bottom.min(target.min.y + reach).max(shown.max.y);
                }
                if target != shown {
                    ui.scroll_to_rect(target, None);
                }
            }
            inner
        });
        self.scrolls.insert(
            salt,
            Scrolled {
                max: (output.content_size.y - output.inner_rect.height()).max(0.0),
                offset: output.state.clamped_offset().y,
                controls: kit.ids.len() > before,
            },
        );
        if let Some(response) = stop {
            focus_ring(ui, &response, view, size::RADIUS, kit.palette);
        }
        output.inner
    }

    /// Gives `response` keyboard focus if the page asked for it.
    fn claim(&mut self, response: &egui::Response) {
        if self.focus_primary && self.page == self.drawing {
            self.focus_primary = false;
            give_focus(&response.ctx, response.id);
        }
    }

    /// The bar across the top of every page but the main one: Back, the title (with a
    /// `note` under it), and a button on the right (label, look, enabled). Returns whether
    /// Back and the right button were clicked.
    fn top_bar(
        ui: &mut Ui,
        kit: &mut Kit,
        title: &str,
        note: Option<&str>,
        right: Option<(&str, Kind, bool)>,
    ) -> (bool, bool) {
        let p = kit.palette;
        let (bar, _) =
            ui.allocate_exact_size(vec2(ui.available_width(), size::TARGET), Sense::hover());
        let back = ui
            .scope_builder(
                UiBuilder::new()
                    .max_rect(bar)
                    .layout(Layout::left_to_right(Align::Center)),
                |ui| kit.back_button(ui),
            )
            .inner;
        let left = back.rect.right() + size::SPACE + 4.0;
        let mut right_edge = bar.right();
        let mut right_clicked = false;
        if let Some((label, kind, enabled)) = right {
            let width = button_width(ui, label).max(120.0);
            let response = ui
                .scope_builder(
                    UiBuilder::new()
                        .max_rect(bar)
                        .layout(Layout::right_to_left(Align::Center)),
                    |ui| kit.button(ui, label, kind, Some(width), enabled),
                )
                .inner;
            right_edge = response.rect.left() - size::SPACE;
            right_clicked = response.clicked();
        }
        let title_rect = Rect::from_min_max(pos2(left, bar.top()), pos2(right_edge, bar.bottom()));
        // A note too long for the space beside the title goes on its own line under the bar,
        // so a warning ("…, so CarPlay disconnects.") is never cut short; so does one beside a
        // title that needs the whole bar.
        let cut = |text: &str, font: FontId| {
            one_line(ui.painter(), text, font, p.text_dim, title_rect.width()).elided
        };
        let (beside, under) = match note {
            Some(note)
                if cut(note, FontId::new(size::SMALL, FontFamily::Proportional))
                    || cut(title, FontId::new(size::TITLE, semibold())) =>
            {
                (None, Some(note))
            }
            note => (note, None),
        };
        match beside {
            Some(note) => {
                let (top, bottom) = title_rect.split_top_bottom_at_fraction(0.56);
                text_in(
                    ui,
                    top.translate(vec2(0.0, 2.0)),
                    title,
                    size::TITLE,
                    p.text,
                    true,
                );
                text_in(
                    ui,
                    bottom.translate(vec2(0.0, -4.0)),
                    note,
                    size::SMALL,
                    p.text_dim,
                    false,
                );
            }
            None => page_title(ui, title_rect, title, p.text),
        }
        ui.add_space(size::GAP);
        if let Some(note) = under {
            text(ui, note, size::SMALL, p.text_dim, false);
            ui.add_space(size::GAP);
        }
        (back.clicked(), right_clicked)
    }

    // ---- Main page -------------------------------------------------------------------

    fn home(
        &mut self,
        ui: &mut Ui,
        kit: &mut Kit,
        model: &HomeModel,
        actions: &mut Vec<HomeAction>,
    ) {
        let p = kit.palette;
        let width = ui.available_width();
        let narrow = width < 600.0;
        let (bar, _) = ui.allocate_exact_size(vec2(width, size::TARGET), Sense::hover());
        // Stopped, nothing could take a change of settings.
        let title_right = if matches!(model.connection, Connection::Stopped) {
            bar.right()
        } else {
            let gear = ui
                .scope_builder(
                    UiBuilder::new()
                        .max_rect(bar)
                        .layout(Layout::right_to_left(Align::Center)),
                    |ui| kit.settings_button(ui, narrow),
                )
                .inner;
            if gear.clicked() {
                self.go(Page::Settings);
            }
            gear.rect.left() - size::SPACE
        };
        let title_rect = Rect::from_min_max(bar.min, pos2(title_right, bar.bottom()));
        text_in(
            ui,
            title_rect,
            &model.receiver_name,
            size::TITLE,
            p.text,
            true,
        );
        ui.add_space(size::GAP);
        if !model.findings.is_empty() {
            self.problem_banner(ui, kit, model, actions);
            ui.add_space(size::GAP);
        }

        let body = ui.available_rect_before_wrap();
        if narrow {
            self.scroll(ui, kit, "home", |this, ui, kit| {
                this.hero(ui, kit, model, actions);
                ui.add_space(size::GUTTER - size::GAP);
                this.side(ui, kit, model);
            });
            return;
        }
        let guided = matches!(
            model.connection,
            Connection::Pairing { .. }
                | Connection::PairingCode { .. }
                | Connection::Connecting {
                    just_paired: true,
                    ..
                }
        );
        let right_w = if guided {
            (body.width() * 0.34).clamp(240.0, 380.0)
        } else {
            ((body.width() - size::GUTTER) * 0.42).min(440.0)
        };
        let left = Rect::from_min_max(
            body.min,
            pos2(body.right() - right_w - size::GUTTER, body.bottom()),
        );
        let right = Rect::from_min_max(pos2(body.right() - right_w, body.top()), body.max);
        ui.scope_builder(
            UiBuilder::new()
                .max_rect(left)
                .layout(Layout::top_down(Align::Min)),
            |ui| {
                self.scroll(ui, kit, "home-main", |this, ui, kit| {
                    this.hero(ui, kit, model, actions);
                });
            },
        );
        ui.scope_builder(
            UiBuilder::new()
                .max_rect(right)
                .layout(Layout::top_down(Align::Min)),
            |ui| {
                self.scroll(ui, kit, "home-side", |this, ui, kit| {
                    this.side(ui, kit, model);
                });
            },
        );
    }

    /// What the receiver is doing, and the action that fits: the left of the main page.
    fn hero(
        &mut self,
        ui: &mut Ui,
        kit: &mut Kit,
        model: &HomeModel,
        actions: &mut Vec<HomeAction>,
    ) {
        let p = kit.palette;
        let name = model.pairing_name();
        match &model.connection {
            Connection::Starting(what) => {
                let what = match what.render(kit.language) {
                    what if what.is_empty() => kit.t("status.starting"),
                    what => what,
                };
                display(ui, p, &what);
                let next = kit.t(if model.findings.is_empty() {
                    "main.starting.wait"
                } else {
                    "main.starting.fix"
                });
                paragraph(ui, &next, size::BODY, p.text_dim, p.text);
            }
            Connection::Stopped => {
                display(ui, p, &kit.t("main.stopped.title"));
                paragraph(
                    ui,
                    &kit.t("main.stopped.detail"),
                    size::BODY,
                    p.text_dim,
                    p.text,
                );
                if model.can_quit {
                    ui.add_space(size::GAP);
                    let quit = kit.button(ui, &kit.t("button.quit"), Kind::Primary, None, true);
                    self.claim(&quit);
                    if quit.clicked() {
                        actions.push(HomeAction::Quit);
                    }
                }
            }
            Connection::Idle => self.waiting(ui, kit, model, actions),
            Connection::Pairing { .. } => {
                let title = kit.t(if model.phones.is_empty() {
                    "main.pairing.title-first"
                } else {
                    "main.pairing.title"
                });
                display(ui, p, &title);
                pairing_steps(ui, kit, name, 0);
                ui.add_space(size::GAP);
                text(
                    ui,
                    &kit.t_with("main.pairing.not-found", &[("name", Arg::from(name))]),
                    size::SMALL,
                    p.text,
                    true,
                );
                ui.add_space(-4.0);
                paragraph(
                    ui,
                    &kit.t("main.pairing.not-found-help"),
                    size::SMALL,
                    p.text_dim,
                    p.text,
                );
            }
            Connection::PairingCode { .. } => {
                display(ui, p, &kit.t("main.code.title"));
                pairing_steps(ui, kit, name, 4);
            }
            Connection::Connecting { phone, just_paired } => {
                let title = phone.as_deref().map_or_else(
                    || kit.t("main.connecting.title"),
                    |phone| {
                        kit.t_with(
                            "main.connecting.title-named",
                            &[("phone", Arg::from(phone))],
                        )
                    },
                );
                display(ui, p, &title);
                if *just_paired {
                    pairing_steps(ui, kit, name, 5);
                } else {
                    // An iPhone that paired before: no steps, it is not asked again.
                    paragraph(
                        ui,
                        &kit.t("main.connecting.reconnecting"),
                        size::BODY,
                        p.text_dim,
                        p.text,
                    );
                }
            }
            Connection::CarPlay {
                phone,
                in_front: false,
            } => {
                display(ui, p, &kit.t("main.carplay.title"));
                paragraph(
                    ui,
                    &kit.t_rich("main.carplay.connected", &[("phone", Arg::from(phone))]),
                    size::BODY,
                    p.text_dim,
                    p.text,
                );
                ui.add_space(size::GAP);
                ui.horizontal_wrapped(|ui| {
                    ui.spacing_mut().item_spacing = vec2(size::SPACE - 4.0, size::GAP);
                    let back = kit.button(
                        ui,
                        &kit.t("button.back-to-carplay"),
                        Kind::Primary,
                        None,
                        true,
                    );
                    self.claim(&back);
                    if back.clicked() {
                        actions.push(HomeAction::ReturnToCarPlay);
                    }
                    if kit
                        .button(ui, &kit.t("button.disconnect"), Kind::Secondary, None, true)
                        .clicked()
                    {
                        actions.push(HomeAction::Disconnect);
                    }
                });
                paragraph(
                    ui,
                    &kit.t("main.carplay.disconnect-note"),
                    size::SMALL,
                    p.text_dim,
                    p.text,
                );
            }
            Connection::CarPlay {
                phone,
                in_front: true,
            } => {
                display(ui, p, &kit.t("main.carplay-starting.title"));
                paragraph(
                    ui,
                    &kit.t_rich(
                        "main.carplay-starting.detail",
                        &[("phone", Arg::from(phone))],
                    ),
                    size::BODY,
                    p.text_dim,
                    p.text,
                );
                ui.add_space(size::GAP);
                let disconnect =
                    kit.button(ui, &kit.t("button.disconnect"), Kind::Secondary, None, true);
                self.claim(&disconnect);
                if disconnect.clicked() {
                    actions.push(HomeAction::Disconnect);
                }
            }
        }
    }

    /// Waiting for a paired iPhone, with "Pair a new iPhone".
    fn waiting(
        &mut self,
        ui: &mut Ui,
        kit: &mut Kit,
        model: &HomeModel,
        actions: &mut Vec<HomeAction>,
    ) {
        let p = kit.palette;
        if !model.bluetooth {
            display(ui, p, &kit.t("main.waiting.title"));
            paragraph(
                ui,
                &kit.t("main.waiting.no-bluetooth"),
                size::BODY,
                p.text_dim,
                p.text,
            );
            return;
        }
        let (title, detail) = if model.phones.is_empty() {
            ("main.no-phone.title", "main.no-phone.detail")
        } else {
            ("main.waiting.title", "main.waiting.detail")
        };
        display(ui, p, &kit.t(title));
        paragraph(ui, &kit.t(detail), size::BODY, p.text_dim, p.text);
        ui.add_space(size::GAP);
        let pair = kit.button(ui, &kit.t("button.pair"), Kind::Primary, None, true);
        self.claim(&pair);
        if pair.clicked() {
            actions.push(HomeAction::OpenPairing);
        }
        paragraph(
            ui,
            &pairing_window(kit, model),
            size::SMALL,
            p.text_dim,
            p.text,
        );
    }

    /// The right of the main page: the pairing countdown, the code, or the paired iPhones.
    fn side(&mut self, ui: &mut Ui, kit: &mut Kit, model: &HomeModel) {
        let p = kit.palette;
        let name = Arg::from(model.pairing_name());
        match &model.connection {
            Connection::Pairing { seconds_left } => {
                card(ui, p, |ui| {
                    if let Some(seconds) = *seconds_left {
                        let (rect, _) = ui.allocate_exact_size(vec2(84.0, 84.0), Sense::hover());
                        #[allow(clippy::cast_precision_loss)]
                        let fraction = seconds as f32 / model.pairing_window_secs.max(1) as f32;
                        countdown(
                            ui.painter(),
                            rect.center(),
                            38.0,
                            fraction,
                            &clock(seconds),
                            p,
                        );
                        ui.add_space(4.0);
                    }
                    text(ui, &kit.t("main.ready.title"), size::HEADING, p.text, true);
                    let visible = kit.t_rich(
                        if seconds_left.is_some() {
                            "main.ready.timed"
                        } else {
                            "main.ready.untimed"
                        },
                        &[("name", name)],
                    );
                    paragraph(ui, &visible, size::SMALL, p.text_dim, p.text);
                });
            }
            Connection::PairingCode { code } => {
                card(ui, p, |ui| {
                    text(
                        ui,
                        &kit.t("main.code.label"),
                        size::SMALL,
                        p.text_dim,
                        false,
                    );
                    code_text(ui, p, &spaced_code(code));
                    let how = kit.t(if model.confirm_code_here {
                        // The iPhone confirming first, while this device's own dialog still
                        // waits, has left pairings unfinished on Android tablets.
                        model
                            .device
                            .pick("main.code.confirm-here.car", "main.code.confirm-here.tv")
                    } else {
                        "main.code.confirm"
                    });
                    paragraph(ui, &how, size::SMALL, p.text_dim, p.text);
                });
            }
            Connection::Connecting {
                just_paired: true, ..
            } => {
                card(ui, p, |ui| {
                    text(ui, &kit.t("main.paired.title"), size::HEADING, p.text, true);
                    paragraph(
                        ui,
                        &kit.t("main.paired.detail"),
                        size::SMALL,
                        p.text_dim,
                        p.text,
                    );
                });
            }
            // The paired iPhones may not be known.
            Connection::Stopped => {}
            _ => self.phone_list(ui, kit, model),
        }
    }

    /// The first problem as a banner (opens the list), with Fix if anything can be fixed:
    /// the primary button unless the status below offers its own.
    fn problem_banner(
        &mut self,
        ui: &mut Ui,
        kit: &mut Kit,
        model: &HomeModel,
        actions: &mut Vec<HomeAction>,
    ) {
        let Some(first) = model.findings.first() else {
            return;
        };
        let fix = if !model.findings.iter().any(|f| f.fixable) {
            None
        } else if status_has_primary(model) {
            Some(Kind::Secondary)
        } else {
            Some(Kind::Primary)
        };
        let (banner, fix) = kit.banner(
            ui,
            &first.title.render(kit.language),
            &first.detail.render_rich(kit.language),
            model.findings.len() - 1,
            fix,
        );
        if banner.clicked() {
            self.go(Page::Problems);
        }
        if fix.is_some_and(|f| f.clicked()) {
            actions.push(HomeAction::FixProblems);
        }
    }

    fn phone_list(&mut self, ui: &mut Ui, kit: &mut Kit, model: &HomeModel) {
        let p = kit.palette;
        text(ui, &kit.t("main.phones.title"), size::HEADING, p.text, true);
        if model.phones.is_empty() {
            paragraph(
                ui,
                &kit.t("main.phones.none"),
                size::SMALL,
                p.text_dim,
                p.text,
            );
            return;
        }
        let connected = kit.t("main.phones.connected");
        for phone in &model.phones {
            let mut row = Row::new(&phone.name).trailing(Trailing::Chevron).icon(
                Icon::Phone,
                if phone.connected {
                    p.accent
                } else {
                    p.text_dim
                },
            );
            if phone.connected {
                row = row.subtitle(&connected, p.accent);
            }
            if kit.row(ui, row).clicked() {
                self.go(Page::Phone(phone.address.clone()));
            }
        }
    }

    // ---- Settings --------------------------------------------------------------------

    /// The settings being edited, started from the model's. Settings that change while the
    /// pages are open (a save taking effect) show as they now are, but for what the user
    /// changed here.
    fn draft(&mut self, model: &HomeModel) -> Settings {
        let now = &model.settings;
        let Draft { from, edited } = self.draft.get_or_insert_with(|| Draft {
            from: now.clone(),
            edited: now.clone(),
        });
        if from != now {
            // Every field, so that a new setting has to say how it follows.
            let Settings {
                name,
                screen,
                screen_automatic,
                language,
            } = now;
            if edited.name == from.name {
                edited.name.clone_from(name);
            }
            if (edited.screen, edited.screen_automatic) == (from.screen, from.screen_automatic) {
                (edited.screen, edited.screen_automatic) = (*screen, *screen_automatic);
            }
            if edited.language == from.language {
                edited.language = *language;
            }
            from.clone_from(now);
        }
        edited.clone()
    }

    fn settings(
        &mut self,
        ui: &mut Ui,
        kit: &mut Kit,
        model: &HomeModel,
        actions: &mut Vec<HomeAction>,
    ) {
        let p = kit.palette;
        let draft = self.draft(model);
        let changed = draft != model.settings;
        // A new language applies at once; anything else restarts Wi-Fi and Bluetooth.
        let restarts = draft.restarts(&model.settings);
        let note = restarts.then(|| {
            kit.t(if matches!(model.connection, Connection::CarPlay { .. }) {
                "settings.restart-note-carplay"
            } else {
                "settings.restart-note"
            })
        });
        let (title, save) = (kit.t("settings.title"), kit.t("button.save"));
        let (back, save) = Self::top_bar(
            ui,
            kit,
            &title,
            note.as_deref(),
            Some((&save, Kind::Primary, changed)),
        );
        if back {
            self.set_page(Page::Home);
            return;
        }
        if save {
            actions.push(HomeAction::SaveSettings(draft));
            self.set_page(Page::Home);
            return;
        }
        self.scroll(ui, kit, "settings", |this, ui, kit| {
            let (title, call) = (
                kit.t("settings.name.title"),
                kit.t(model.device.pick(
                    "settings.name.explanation.car",
                    "settings.name.explanation.tv",
                )),
            );
            let name = kit.row(
                ui,
                Row::new(&title)
                    .subtitle(&call, p.text_dim)
                    .value(&draft.name)
                    .trailing(Trailing::Chevron),
            );
            this.claim(&name);
            if name.clicked() {
                this.go(Page::Edit(TextField::Name));
            }
            if let Some(screen) = draft.screen {
                let (title, explanation, value) = (
                    kit.t("settings.screen.title"),
                    kit.t("settings.screen.explanation"),
                    kit.t(if draft.screen_automatic {
                        "settings.screen.automatic"
                    } else {
                        screen_name(screen)
                    }),
                );
                let row = Row::new(&title)
                    .subtitle(&explanation, p.text_dim)
                    .value(&value)
                    .trailing(Trailing::Chevron);
                if kit.row(ui, row).clicked() {
                    this.go(Page::ScreenSize);
                }
            }
            let (title, explanation) = (
                kit.t("settings.language.title"),
                kit.t("settings.language.explanation"),
            );
            // The language's own name, in its own fonts.
            let (value, named) = match draft.language {
                LanguageSetting::Automatic => (
                    kit.t_with(
                        "settings.language.automatic-value",
                        &[("language", Arg::from(model.system_language.name()))],
                    ),
                    model.system_language,
                ),
                LanguageSetting::Chosen(language) => (language.name().to_owned(), language),
            };
            let row = Row::new(&title)
                .subtitle(&explanation, p.text_dim)
                .value(&value)
                .value_in(named)
                .trailing(Trailing::Chevron);
            if kit.row(ui, row).clicked() {
                this.go(Page::Language);
            }
            if let Some(label) = &model.platform_settings {
                let (label, explanation) = (
                    label.render(kit.language),
                    kit.t("settings.platform.explanation"),
                );
                let row = Row::new(&label)
                    .subtitle(&explanation, p.text_dim)
                    .trailing(Trailing::Chevron);
                if kit.row(ui, row).clicked() {
                    actions.push(HomeAction::OpenPlatformSettings);
                }
            }
            ui.add_space(size::GAP);
            // On every device, also where Quit is not offered. Linux: the window closes and the
            // program starts again (`main`). Android: the receiver stops and starts, and the app
            // stays open. The main page shows it stopping and starting.
            let (title, explanation) = (
                kit.t("settings.restart.title"),
                kit.t("settings.restart.explanation"),
            );
            let restart = Row::new(&title)
                .subtitle(&explanation, p.text_dim)
                .height(size::MIN_TARGET);
            if kit.row(ui, restart).clicked() {
                actions.push(HomeAction::Restart);
                this.set_page(Page::Home);
            }
            if model.can_quit {
                // Linux: the program ends with its window. Android: the app closes, and stays
                // closed when the device restarts (`Closing.kt`).
                let (title, explanation) = (
                    kit.t("settings.quit.title"),
                    kit.t("settings.quit.explanation"),
                );
                let quit = Row::new(&title)
                    .subtitle(&explanation, p.text_dim)
                    .height(size::MIN_TARGET);
                if kit.row(ui, quit).clicked() {
                    actions.push(HomeAction::Quit);
                }
            }
        });
    }

    fn edit_page(&mut self, ui: &mut Ui, kit: &mut Kit, model: &HomeModel, field: TextField) {
        let p = kit.palette;
        let draft = self.draft(model);
        let opened = self.edit.is_none();
        let mut value = self.edit.take().unwrap_or_else(|| match field {
            TextField::Name => draft.name.clone(),
        });
        let problem = field.problem(&value);
        let title = kit.t(match field {
            TextField::Name => "settings.name.title",
        });
        let done_label = kit.t("button.done");
        let (back, mut done) = Self::top_bar(
            ui,
            kit,
            &title,
            None,
            Some((&done_label, Kind::Primary, problem.is_none())),
        );
        if back {
            self.set_page(Page::Settings);
            return;
        }

        let (field_rect, _) =
            ui.allocate_exact_size(vec2(ui.available_width(), size::TARGET), Sense::hover());
        ui.painter()
            .rect_filled(field_rect, size::RADIUS, p.surface);
        ui.painter().rect_stroke(
            field_rect,
            size::RADIUS,
            egui::Stroke::new(2.0, p.accent),
            egui::StrokeKind::Inside,
        );
        let inner = field_rect.shrink2(vec2(18.0, 8.0));
        // A tap on the field brings the on-screen keyboard back, so a key pressed once (or
        // a keyboard that is gone) never leaves a touch screen without one.
        let tapped = ui.input(|i| {
            i.pointer.any_pressed()
                && i.pointer
                    .press_origin()
                    .is_some_and(|pos| field_rect.contains(pos))
        });
        if tapped {
            self.physical_keyboard = false;
        }
        let font = FontId::new(size::BODY + 2.0, FontFamily::Proportional);
        if self.physical_keyboard {
            let id = Id::unique(EDIT_ID);
            ui.memory_mut(|m| m.request_focus(id));
            let edit = egui::TextEdit::singleline(&mut value)
                .id(id)
                .font(font)
                .frame(Frame::NONE)
                .char_limit(MAX_NAME_BYTES * 2)
                .desired_width(inner.width())
                .align(egui::Align2::LEFT_CENTER);
            ui.put(inner, edit);
            if ui.input(|i| i.key_pressed(Key::Enter)) {
                done = field.problem(&value).is_none();
            }
        } else {
            let galley = ui
                .painter()
                .layout_no_wrap(value.clone(), font.clone(), p.text);
            // Show the end of a long value, where typing happens.
            let caret_x = (inner.left() + galley.size().x).min(inner.right() - 4.0);
            if !value.is_empty() {
                let text_rect = Rect::from_min_max(inner.min, pos2(caret_x, inner.max.y));
                let offset = (galley.size().x - text_rect.width()).max(0.0);
                ui.painter().with_clip_rect(text_rect).galley(
                    pos2(
                        inner.left() - offset,
                        inner.center().y - galley.size().y / 2.0,
                    ),
                    galley,
                    p.text,
                );
            }
            let caret_x = if value.is_empty() {
                inner.left()
            } else {
                caret_x
            };
            ui.painter().rect_filled(
                Rect::from_center_size(pos2(caret_x + 2.0, inner.center().y), vec2(3.0, 30.0)),
                1.0,
                p.accent,
            );
        }
        let help = problem.as_ref().map_or_else(
            || match field {
                TextField::Name => kit.t_with(
                    model
                        .device
                        .pick("settings.name.help.car", "settings.name.help.tv"),
                    &[("count", Arg::from(MAX_NAME_BYTES))],
                ),
            },
            |problem| problem.render(kit.language),
        );
        let help_color = if problem.is_some() && !value.is_empty() {
            p.warning
        } else {
            p.text_dim
        };
        text(ui, &help, size::SMALL, help_color, false);

        if !self.physical_keyboard {
            let rest = ui.available_rect_before_wrap();
            let claim = self.page == self.drawing && std::mem::take(&mut self.focus_primary);
            let was_empty = value.is_empty();
            if let Some(press) = self.keyboard.show(ui, kit, rest, claim)
                && keyboard::apply(&mut value, &press, MAX_NAME_BYTES * 2)
            {
                done = field.problem(&value).is_none();
            }
            // A name starts with a capital: Shift turns on when the field opens empty or is
            // emptied, and Shift itself can still turn it off for a lower-case first letter.
            if value.is_empty() && (opened || !was_empty) && field == TextField::Name {
                self.keyboard.shift = true;
            }
        }

        if done {
            if let Some(Draft { edited: d, .. }) = self.draft.as_mut() {
                match field {
                    TextField::Name => value.trim().clone_into(&mut d.name),
                }
            }
            self.set_page(Page::Settings);
        } else {
            self.edit = Some(value);
        }
    }

    fn screen_size(&mut self, ui: &mut Ui, kit: &mut Kit, model: &HomeModel) {
        let p = kit.palette;
        let draft = self.draft(model);
        let title = kit.t("settings.screen.title");
        let (back, _) = Self::top_bar(ui, kit, &title, None, None);
        if back {
            self.set_page(Page::Settings);
            return;
        }
        paragraph(
            ui,
            &kit.t("settings.screen.page-explanation"),
            size::SMALL,
            p.text_dim,
            p.text,
        );
        let current = draft.screen;
        // `None` is Automatic.
        let mut sizes: Vec<Option<ScreenSize>> = vec![None];
        sizes.extend(SCREEN_SIZES.iter().copied().map(Some));
        if let Some(current) = current
            && !SCREEN_SIZES.contains(&current)
        {
            sizes.insert(1, Some(current));
        }
        let options: Vec<_> = sizes
            .iter()
            .map(|&option| screen_option(kit, option, &draft, self.screen_px))
            .collect();
        let rows: Vec<_> = options
            .iter()
            .map(|(title, subtitle, selected, accent)| {
                let row =
                    Row::new(title).subtitle(subtitle, if *accent { p.accent } else { p.text_dim });
                (row, *selected)
            })
            .collect();
        let chosen = self
            .choices(ui, kit, "screen-sizes", &rows)
            .map(|i| sizes[i]);
        if let Some(option) = chosen {
            if let Some(Draft { edited: d, .. }) = self.draft.as_mut() {
                match option {
                    None => {
                        d.screen_automatic = true;
                        // Back to the size the receiver picked, if it had picked one.
                        if model.settings.screen_automatic {
                            d.screen = model.settings.screen;
                        }
                    }
                    Some(size) => {
                        d.screen_automatic = false;
                        d.screen = Some(size);
                    }
                }
            }
            self.set_page(Page::Settings);
        }
    }

    fn language(&mut self, ui: &mut Ui, kit: &mut Kit, model: &HomeModel) {
        let p = kit.palette;
        let draft = self.draft(model);
        let title = kit.t("settings.language.title");
        let (back, _) = Self::top_bar(ui, kit, &title, None, None);
        if back {
            self.set_page(Page::Settings);
            return;
        }
        let automatic = kit.t("settings.language.automatic");
        let system = model.system_language;
        // Automatic, then every language by its own name, in its own fonts.
        let mut rows = vec![(
            Row::new(&automatic)
                .subtitle(system.name(), p.text_dim)
                .subtitle_in(system),
            draft.language == LanguageSetting::Automatic,
        )];
        rows.extend(Language::ALL.iter().map(|&language| {
            (
                Row::new(language.name()).title_in(language),
                draft.language == LanguageSetting::Chosen(language),
            )
        }));
        if let Some(index) = self.choices(ui, kit, "languages", &rows) {
            if let Some(Draft { edited: d, .. }) = self.draft.as_mut() {
                d.language = index
                    .checked_sub(1)
                    .map_or(LanguageSetting::Automatic, |i| {
                        LanguageSetting::Chosen(Language::ALL[i])
                    });
            }
            self.set_page(Page::Settings);
        }
    }

    /// A list of choices, each a row with a check mark if it is chosen (`true`), in two
    /// columns on landscape screens so that up to ten fit without scrolling. The chosen
    /// one takes the focus the page offers. Returns the index of the row pressed.
    fn choices(
        &mut self,
        ui: &mut Ui,
        kit: &mut Kit,
        salt: &'static str,
        rows: &[(Row<'_>, bool)],
    ) -> Option<usize> {
        let area = ui.available_rect_before_wrap();
        let columns: usize = if area.width() >= 600.0 { 2 } else { 1 };
        #[allow(clippy::cast_precision_loss)]
        let cell_w = (area.width() - size::GAP * (columns as f32 - 1.0)) / columns as f32;
        let mut chosen = None;
        self.scroll(ui, kit, salt, |this, ui, kit| {
            for (line, pair) in rows.chunks(columns).enumerate() {
                ui.horizontal(|ui| {
                    for (column, &(row, selected)) in pair.iter().enumerate() {
                        let row = row.trailing(if selected {
                            Trailing::Check
                        } else {
                            Trailing::Nothing
                        });
                        let response = ui
                            .scope_builder(
                                UiBuilder::new()
                                    .max_rect(Rect::from_min_size(
                                        ui.cursor().min,
                                        vec2(cell_w, size::TARGET),
                                    ))
                                    .layout(Layout::top_down(Align::Min)),
                                |ui| kit.row(ui, row),
                            )
                            .inner;
                        ui.allocate_rect(response.rect, Sense::hover());
                        if selected {
                            this.claim(&response);
                        }
                        if response.clicked() {
                            chosen = Some(line * columns + column);
                        }
                    }
                });
            }
        });
        chosen
    }

    // ---- One phone, problems -----------------------------------------------------------

    fn phone(
        &mut self,
        ui: &mut Ui,
        kit: &mut Kit,
        model: &HomeModel,
        address: &str,
        actions: &mut Vec<HomeAction>,
    ) {
        let p = kit.palette;
        let Some(phone) = model.phones.iter().find(|ph| ph.address == address) else {
            self.set_page(Page::Home);
            return;
        };
        let note = phone.connected.then(|| kit.t("phone.connected-now"));
        let (back, _) = Self::top_bar(ui, kit, &phone.name, note.as_deref(), None);
        if back {
            self.set_page(Page::Home);
            return;
        }
        card(ui, p, |ui| {
            text(
                ui,
                &kit.t("phone.forget.title"),
                size::HEADING,
                p.text,
                true,
            );
            paragraph(
                ui,
                &forget_explanation(kit, phone, model),
                size::SMALL,
                p.text_dim,
                p.text,
            );
            ui.add_space(4.0);
            if self.confirm_forget {
                text(
                    ui,
                    &kit.t_with("phone.confirm", &[("phone", Arg::from(&phone.name))]),
                    size::BODY,
                    p.text,
                    true,
                );
                // Side by side, the same width (the wider label's, at least 180 points); one
                // under the other where they do not fit across.
                let (forget, cancel) = (kit.t("button.forget"), kit.t("button.cancel"));
                let width = button_width(ui, &forget)
                    .max(button_width(ui, &cancel))
                    .max(180.0)
                    .min(ui.available_width());
                ui.horizontal_wrapped(|ui| {
                    ui.spacing_mut().item_spacing = vec2(size::SPACE - 4.0, size::GAP);
                    let forget = kit.button(ui, &forget, Kind::Danger, Some(width), true);
                    self.claim(&forget);
                    if forget.clicked() {
                        actions.push(HomeAction::Forget(phone.address.clone()));
                        self.set_page(Page::Home);
                    }
                    if kit
                        .button(ui, &cancel, Kind::Secondary, Some(width), true)
                        .clicked()
                    {
                        self.confirm_forget = false;
                        if self.keyboard_nav {
                            self.focus_primary = true;
                        }
                    }
                });
            } else {
                let forget = kit.button(
                    ui,
                    &kit.t("button.forget-phone"),
                    Kind::Secondary,
                    None,
                    true,
                );
                self.claim(&forget);
                if forget.clicked() {
                    self.confirm_forget = true;
                    if self.keyboard_nav {
                        self.focus_primary = true;
                    }
                }
            }
        });
        ui.add_space(size::GAP);
        text(
            ui,
            &kit.t_with("phone.address", &[("address", Arg::from(&phone.address))]),
            size::FINE,
            p.text_dim,
            false,
        );
    }

    fn problems(
        &mut self,
        ui: &mut Ui,
        kit: &mut Kit,
        model: &HomeModel,
        actions: &mut Vec<HomeAction>,
    ) {
        let title = kit.t("problems.title");
        let (back, _) = Self::top_bar(ui, kit, &title, None, None);
        if back {
            self.set_page(Page::Home);
            return;
        }
        // Every Fix fixes all it can (`HomeAction::FixProblems`): the first is the page's
        // primary button, the others the same action again.
        let first_fix = model.findings.iter().position(|f| f.fixable);
        self.scroll(ui, kit, "problems", |this, ui, kit| {
            ui.spacing_mut().item_spacing.y = size::SPACE - 4.0;
            for (index, finding) in model.findings.iter().enumerate() {
                let fix = if first_fix == Some(index) {
                    Kind::Primary
                } else {
                    Kind::Secondary
                };
                this.problem_card(ui, kit, finding, fix, actions);
            }
        });
    }

    /// One problem: what is wrong, what to do, Fix (looking like `fix`) if the receiver can
    /// fix it, and its technical details behind "Details".
    fn problem_card(
        &mut self,
        ui: &mut Ui,
        kit: &mut Kit,
        finding: &Finding,
        fix_kind: Kind,
        actions: &mut Vec<HomeAction>,
    ) {
        let p = kit.palette;
        let open = self.details.contains(&finding.id);
        // Open details sit below their button, where a knob cannot scroll the list (it
        // holds controls): they come into view with the button when they open, and when
        // the button takes the focus.
        let reveal = open && self.reveal.as_ref() == Some(&finding.id);
        let mut toggle = false;
        card(ui, p, |ui| {
            ui.horizontal_top(|ui| {
                let (mark, _) = ui.allocate_exact_size(vec2(28.0, 28.0), Sense::hover());
                warning_mark(ui.painter(), mark.center(), 13.0, p);
                ui.add_space(4.0);
                ui.vertical(|ui| {
                    ui.spacing_mut().item_spacing.y = size::GAP;
                    let (title, detail) = (
                        finding.title.render(kit.language),
                        finding.detail.render_rich(kit.language),
                    );
                    text(ui, &title, size::HEADING, p.text, true);
                    if !detail.is_empty() {
                        ui.add_space(-4.0);
                        paragraph(ui, &detail, size::SMALL, p.text_dim, p.text);
                    }
                    let has_details = !finding.technical.is_empty();
                    // The Details button's rect, and whether it took the focus.
                    let mut button: Option<(Rect, bool)> = None;
                    if finding.fixable || has_details {
                        ui.add_space(4.0);
                        // Details goes under Fix where they do not fit across.
                        ui.horizontal_wrapped(|ui| {
                            ui.spacing_mut().item_spacing = vec2(size::SPACE - 4.0, size::GAP);
                            let fix = kit.t("button.fix");
                            if finding.fixable
                                && kit
                                    .button_as(
                                        ui,
                                        &fix,
                                        &fix,
                                        fix_kind,
                                        Width::AtLeast(120.0),
                                        size::MIN_TARGET,
                                        true,
                                    )
                                    .clicked()
                            {
                                actions.push(HomeAction::FixProblems);
                            }
                            if has_details {
                                let shown_before = kit.focus_shown;
                                let label = kit.t(if open {
                                    "button.hide-details"
                                } else {
                                    "button.details"
                                });
                                let details = kit.button_as(
                                    ui,
                                    &label,
                                    // Tests and screenshots find the button by its problem.
                                    &format!("Details: {title}"),
                                    Kind::Secondary,
                                    Width::AtLeast(0.0),
                                    size::MIN_TARGET,
                                    true,
                                );
                                toggle = details.clicked();
                                let focused = kit.focus_shown != shown_before;
                                button = Some((details.rect, focused));
                            }
                        });
                    }
                    if open && has_details {
                        let inset = Frame::NONE
                            .fill(p.inset)
                            .corner_radius(size::RADIUS - 4)
                            .inner_margin(Margin::symmetric(14, 10))
                            .show(ui, |ui| {
                                ui.set_width(ui.available_width());
                                text(ui, &finding.technical, size::FINE, p.text_dim, false);
                            });
                        if let Some((rect, focused)) = button
                            && (reveal || focused)
                        {
                            let shown = rect.union(inset.response.rect);
                            ui.scroll_to_rect(shown, None);
                            kit.shown_rect = Some(shown);
                        }
                    }
                });
            });
        });
        if reveal {
            self.reveal = None;
        }
        if toggle {
            if open {
                self.details.retain(|id| id != &finding.id);
            } else {
                self.details.push(finding.id.clone());
                self.reveal = Some(finding.id.clone());
            }
        }
    }
}

/// Installs the fonts (and the system's, `fallback`, behind them), the style and the input
/// options once per context, the style again when the appearance changes, and the fonts
/// again when the language draws Han characters with another font first (Chinese and
/// Japanese draw them differently), or its punctuation (Chinese and Japanese in their CJK
/// font). egui keeps `fallback` across new fonts.
fn install(ctx: &Context, dark: bool, language: Language, fallback: Option<&Arc<SystemFonts>>) {
    type Fonts = ([&'static str; 3], [&'static str; 3]);
    let id = Id::unique(STYLE_ID);
    let fonts: Fonts = (
        theme::font_names(language, false),
        theme::punctuation_font_names(language, false),
    );
    let wanted = (dark, fonts);
    let installed: Option<(bool, Fonts)> = ctx.data(|d| d.get_temp(id));
    if installed == Some(wanted) {
        return;
    }
    // Before anything is laid out this pass, so the new fonts apply to it.
    if installed.is_none_or(|(_, fonts)| fonts != wanted.1) {
        ctx.set_fonts(theme::fonts(language));
    }
    if installed.is_none() {
        if let Some(fonts) = fallback {
            ctx.add_font_provider(fonts.clone());
        }
        ctx.options_mut(|o| {
            // The platforms map touches with the scale they pass in (`pixels_per_point`):
            // egui's Ctrl+Minus zoom would shrink the picture away from where touches land.
            o.zoom_with_keyboard = false;
            // A control held down presses when let go, however long it was held, as on a
            // phone: egui drops a press held over 0.8 s (for a context menu, which these
            // screens do not have).
            o.input_options.max_click_duration = f64::INFINITY;
        });
    }
    theme::apply_style(ctx, Palette::for_dark(dark), dark);
    ctx.data_mut(|d| d.insert_temp(id, wanted));
}

/// The offset this frame's turns move a focused scroll area to from `last`, or `None` if
/// they leave it where it is. Down and Tab turn forward, Up and Shift+Tab back (the keys
/// egui moves the focus with); each scrolls `step`, up to the end. A turn the area takes is
/// kept from egui's focus navigation; a turn past its end is left to it, to move on.
fn turn(ctx: &Context, last: Scrolled, step: f32) -> Option<f32> {
    let turns: Vec<bool> = ctx.input(|i| {
        i.events
            .iter()
            .filter_map(|event| match event {
                Event::Key {
                    key,
                    pressed: true,
                    modifiers,
                    ..
                } => match key {
                    Key::ArrowDown | Key::Tab if !modifiers.any() => Some(true),
                    Key::ArrowUp if !modifiers.any() => Some(false),
                    Key::Tab if modifiers.shift_only() => Some(false),
                    _ => None,
                },
                _ => None,
            })
            .collect()
    });
    let mut offset = last.offset;
    let mut scrolled = false;
    let mut moves_on = false;
    for forward in turns {
        let room = if forward { last.max - offset } else { offset };
        moves_on = room <= 0.5;
        if !moves_on {
            scrolled = true;
            offset = if forward {
                (offset + step).min(last.max)
            } else {
                (offset - step).max(0.0)
            };
        }
    }
    if !scrolled {
        return None;
    }
    if !moves_on {
        ctx.memory_mut(|m| m.move_focus(egui::FocusDirection::None));
    }
    Some(offset)
}

/// Focuses the control `id`. The arrow key that asked for it (if any) is used up: egui
/// would otherwise move the focus one control further in its direction.
pub(crate) fn give_focus(ctx: &Context, id: Id) {
    ctx.memory_mut(|m| {
        m.request_focus(id);
        m.move_focus(egui::FocusDirection::None);
    });
    ctx.request_repaint();
}

/// `area` narrowed to at most `widest` points, centred.
fn centered(area: Rect, widest: f32) -> Rect {
    let width = area.width().min(widest);
    Rect::from_min_size(
        pos2(area.center().x - width / 2.0, area.top()),
        vec2(width, area.height()),
    )
}

/// Whether the main page's status ([`HomeUi::hero`]) has a primary button of its own: Quit,
/// Pair a new iPhone, or Back to CarPlay. The problem banner's Fix is secondary then, so the
/// page keeps one primary button, the one for what the state is about.
fn status_has_primary(model: &HomeModel) -> bool {
    match model.connection {
        Connection::Stopped => model.can_quit,
        Connection::Idle => model.bluetooth,
        Connection::CarPlay { in_front, .. } => !in_front,
        Connection::Starting(_)
        | Connection::Pairing { .. }
        | Connection::PairingCode { .. }
        | Connection::Connecting { .. } => false,
    }
}

/// The main status line of the main page.
fn display(ui: &mut Ui, p: Palette, title: &str) {
    text(ui, title, size::DISPLAY, p.text, true);
    ui.add_space(-2.0);
}

/// The pairing guide: five numbered steps. `stage` is the step happening now (4: the code
/// is showing, 5: the iPhone is setting up CarPlay), or 0 when it is not known. `name` is
/// the name iPhones list.
fn pairing_steps(ui: &mut Ui, kit: &Kit, name: &str, stage: u32) {
    let p = kit.palette;
    let steps = [
        kit.t("guide.turn-on"),
        kit.t("guide.open-settings"),
        kit.t_rich("guide.tap-name", &[("name", Arg::from(name))]),
        kit.t("guide.check-code"),
        kit.t("guide.connect"),
    ];
    ui.add_space(4.0);
    for (number, text) in (1..).zip(&steps) {
        let state = if stage == 0 || number > stage {
            StepState::Open
        } else if number == stage {
            StepState::Current
        } else {
            StepState::Done
        };
        step(ui, p, number, text, state);
    }
}

/// The pairing code, as large as fits the width (at most [`size::CODE`]).
fn code_text(ui: &mut Ui, p: Palette, code: &str) {
    let width = ui.available_width();
    let layout = |font_size: f32| {
        let mut job = LayoutJob::default();
        job.append(
            code,
            0.0,
            egui::TextFormat {
                font_id: FontId::new(font_size, semibold()),
                color: p.text,
                extra_letter_spacing: font_size * 0.04,
                ..egui::TextFormat::default()
            },
        );
        ui.painter().layout_job(job)
    };
    let mut galley = layout(size::CODE);
    if galley.size().x > width {
        galley = layout(
            (size::CODE * width / galley.size().x)
                .floor()
                .max(size::HEADING),
        );
    }
    let (rect, _) = ui.allocate_exact_size(galley.size(), Sense::hover());
    ui.painter().galley(rect.min, galley, p.text);
}

/// `"123456"` as `"123 456"`, easier to compare at a glance.
fn spaced_code(code: &str) -> String {
    if code.len() == 6 && code.is_ascii() {
        format!("{} {}", &code[..3], &code[3..])
    } else {
        code.to_owned()
    }
}

/// Seconds as minutes and seconds: `2:41`.
fn clock(seconds: u32) -> String {
    format!("{}:{:02}", seconds / 60, seconds % 60)
}

/// How long "Pair a new iPhone" lets new iPhones find this device: in minutes when the
/// time is whole minutes, else in seconds.
fn pairing_window(kit: &Kit, model: &HomeModel) -> String {
    let seconds = model.pairing_window_secs;
    let (key, count) = if seconds > 0 && seconds.is_multiple_of(60) {
        let key = model.device.pick(
            "main.pair-window.minutes.car",
            "main.pair-window.minutes.tv",
        );
        (key, seconds / 60)
    } else {
        let key = model.device.pick(
            "main.pair-window.seconds.car",
            "main.pair-window.seconds.tv",
        );
        (key, seconds)
    };
    kit.t_with(key, &[("count", Arg::from(count))])
}

/// A screen size's name (its message); the pixels go under it.
fn screen_name(size: ScreenSize) -> &'static str {
    match (size.width, size.height) {
        (800, 480) => "settings.screen.small",
        (1024, 600) => "settings.screen.medium",
        (1280, 480) => "settings.screen.wide",
        (1280, 720) => "settings.screen.hd",
        (1920, 720) => "settings.screen.extra-wide",
        (1920, 1080) => "settings.screen.full-hd",
        _ => "settings.screen.custom",
    }
}

/// One screen size choice (`None`: Automatic): its title, the line under it, whether it is
/// chosen, and whether that line is this screen's size.
fn screen_option(
    kit: &Kit,
    option: Option<ScreenSize>,
    draft: &Settings,
    this_screen: (u32, u32),
) -> (String, String, bool, bool) {
    let pixels = |size: ScreenSize| {
        [
            ("width", Arg::from(u32::from(size.width))),
            ("height", Arg::from(u32::from(size.height))),
        ]
    };
    match option {
        None => (
            kit.t("settings.screen.automatic"),
            match draft.screen.filter(|_| draft.screen_automatic) {
                Some(now) => kit.t_with("settings.screen.size-now", &pixels(now)),
                None => kit.t("settings.screen.picks"),
            },
            draft.screen_automatic,
            false,
        ),
        Some(option) => {
            let matches = (u32::from(option.width), u32::from(option.height)) == this_screen;
            (
                kit.t(screen_name(option)),
                if matches {
                    kit.t_with("settings.screen.size-this-screen", &pixels(option))
                } else {
                    // Only numbers: the same in every language.
                    format!("{} \u{d7} {}", option.width, option.height)
                },
                !draft.screen_automatic && draft.screen == Some(option),
                matches,
            )
        }
    }
}

/// What Forget does to this phone.
fn forget_explanation(kit: &Kit, phone: &PairedPhone, model: &HomeModel) -> String {
    let key = match (model.device, phone.connected) {
        (Device::Car, false) => "phone.forget.explanation.car",
        (Device::Tv, false) => "phone.forget.explanation.tv",
        (Device::Car, true) => "phone.forget.explanation-connected.car",
        (Device::Tv, true) => "phone.forget.explanation-connected.tv",
    };
    kit.t_rich(key, &[("receiver", Arg::from(&model.receiver_name))])
}

#[cfg(test)]
mod tests;
