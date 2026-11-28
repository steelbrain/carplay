//! The home screen driven headless: synthetic touches and keys in, actions out.

#![allow(clippy::assert_is_empty, clippy::map_unwrap_or)]

use std::collections::{BTreeSet, VecDeque};

use egui::{Event, Modifiers, PointerButton, Pos2, RawInput, Vec2};

use super::*;
use crate::i18n::Text;
use crate::model::Finding;

struct Harness {
    ctx: Context,
    home: HomeUi,
    model: HomeModel,
    size: Vec2,
    time: f64,
    /// Every text the last frame drew, one per line.
    text: String,
    /// The texts of `text` wholly inside their clip rectangle: not scrolled out of view.
    shown: String,
    /// The texts of `text` cut short with an ellipsis.
    cut: String,
    /// The texts of `text` with a part smaller than 18 points.
    small: String,
    /// Every text the last frame drew, laid out.
    galleys: Vec<Arc<egui::Galley>>,
}

/// Which texts [`collect_text`] collects.
#[derive(Clone, Copy)]
enum Texts {
    All,
    /// Only text wholly inside this clip rectangle.
    Inside(Rect),
    /// Only text cut short with an ellipsis. Not the banner's explanation, which shows up to
    /// two lines on purpose, one under a title that wraps (the problems page has all of it).
    Cut,
    /// Only text with a part smaller than 18 points.
    Small,
}

/// Every text a shape draws, laid out.
fn collect_galleys(shape: &egui::Shape, out: &mut Vec<Arc<egui::Galley>>) {
    match shape {
        egui::Shape::Text(t) => out.push(t.galley.clone()),
        egui::Shape::Vec(shapes) => shapes.iter().for_each(|s| collect_galleys(s, out)),
        _ => {}
    }
}

/// Whether `galley` is a banner's explanation: secondary text cut at one or two lines.
fn banner_explanation(galley: &egui::Galley) -> bool {
    galley.job.wrap.max_rows <= 2
        && galley
            .job
            .sections
            .first()
            .is_some_and(|s| (s.format.font_id.size - size::SMALL).abs() < 0.01)
}

/// Appends the text a shape draws, one per line.
fn collect_text(shape: &egui::Shape, which: Texts, out: &mut String) {
    match shape {
        egui::Shape::Text(t) => {
            let wanted = match which {
                Texts::All => true,
                Texts::Inside(c) => c.expand(0.5).contains_rect(t.visual_bounding_rect()),
                Texts::Cut => t.galley.elided && !banner_explanation(&t.galley),
                Texts::Small => t
                    .galley
                    .job
                    .sections
                    .iter()
                    .any(|s| s.format.font_id.size < 18.0),
            };
            if wanted {
                out.push_str(t.galley.text());
                out.push('\n');
            }
        }
        egui::Shape::Vec(shapes) => shapes.iter().for_each(|s| collect_text(s, which, out)),
        _ => {}
    }
}

impl Harness {
    fn new(model: HomeModel) -> Self {
        let mut harness = Self {
            ctx: Context::default(),
            home: HomeUi::new(),
            model,
            size: vec2(800.0, 480.0),
            time: 0.0,
            text: String::new(),
            shown: String::new(),
            cut: String::new(),
            small: String::new(),
            galleys: Vec::new(),
        };
        // Fonts are installed on the first frame and usable from the second.
        harness.frame(Vec::new());
        harness.frame(Vec::new());
        harness
    }

    fn frame(&mut self, events: Vec<Event>) -> Vec<HomeAction> {
        let raw = RawInput {
            screen_rect: Some(Rect::from_min_size(Pos2::ZERO, self.size)),
            time: Some(self.time),
            events,
            ..RawInput::default()
        };
        self.time += 0.1;
        let (home, model) = (&mut self.home, &self.model);
        let mut actions = Vec::new();
        let output = self
            .ctx
            .run_pass(raw, |ctx| actions = home.show(ctx, model));
        self.text.clear();
        self.shown.clear();
        self.cut.clear();
        self.small.clear();
        self.galleys.clear();
        for clipped in &output.shapes {
            collect_galleys(&clipped.shape, &mut self.galleys);
            collect_text(&clipped.shape, Texts::All, &mut self.text);
            let inside = Texts::Inside(clipped.clip_rect);
            collect_text(&clipped.shape, inside, &mut self.shown);
            collect_text(&clipped.shape, Texts::Cut, &mut self.cut);
            collect_text(&clipped.shape, Texts::Small, &mut self.small);
        }
        output.drop_without_applying_deltas();
        actions
    }

    fn key(&mut self, key: Key) -> Vec<HomeAction> {
        let press = |pressed| Event::Key {
            key,
            physical_key: None,
            pressed,
            repeat: false,
            modifiers: Modifiers::NONE,
        };
        let mut actions = self.frame(vec![press(true), press(false)]);
        actions.extend(self.frame(Vec::new()));
        actions
    }

    fn target(&self, label: &str) -> Rect {
        self.home
            .targets()
            .iter()
            .find(|t| t.label == label)
            .map(|t| t.rect)
            .unwrap_or_else(|| {
                panic!(
                    "no control {label:?} on {:?}; have {:?}",
                    self.home.page(),
                    self.labels()
                )
            })
    }

    fn labels(&self) -> Vec<String> {
        self.home
            .targets()
            .iter()
            .map(|t| t.label.clone())
            .collect()
    }

    fn click(&mut self, label: &str) -> Vec<HomeAction> {
        let pos = self.target(label).center();
        let mut actions = self.frame(vec![
            Event::PointerMoved(pos),
            Event::PointerButton {
                pos,
                button: PointerButton::Primary,
                pressed: true,
                modifiers: Modifiers::NONE,
            },
        ]);
        actions.extend(self.frame(vec![
            Event::PointerButton {
                pos,
                button: PointerButton::Primary,
                pressed: false,
                modifiers: Modifiers::NONE,
            },
            Event::PointerGone,
        ]));
        actions.extend(self.frame(Vec::new()));
        actions
    }

    fn focused(&self) -> Option<String> {
        let id = self.ctx.memory(egui::Memory::focused)?;
        let rect = self.ctx.read_response(id)?.rect;
        self.home
            .targets()
            .iter()
            .find(|t| t.rect == rect)
            .map(|t| t.label.clone())
    }
}

fn phone(name: &str, address: &str, connected: bool) -> PairedPhone {
    PairedPhone {
        name: name.to_owned(),
        address: address.to_owned(),
        connected,
        carplay_key: true,
    }
}

fn idle() -> HomeModel {
    HomeModel {
        connection: Connection::Idle,
        phones: vec![phone("Anna's iPhone", "AA:BB:CC:DD:EE:01", false)],
        ..HomeModel::default()
    }
}

fn running(in_front: bool) -> HomeModel {
    HomeModel {
        connection: Connection::CarPlay {
            phone: "Anna's iPhone".into(),
            in_front,
        },
        phones: vec![phone("Anna's iPhone", "AA:BB:CC:DD:EE:01", true)],
        ..HomeModel::default()
    }
}

#[test]
fn pair_button_opens_pairing_by_touch_and_by_keys() {
    let mut h = Harness::new(idle());
    assert_eq!(h.click("Pair a new iPhone"), [HomeAction::OpenPairing]);
    // Nothing focused: the first arrow focuses the main control, Enter presses it.
    let mut h = Harness::new(idle());
    assert!(h.key(Key::ArrowDown).is_empty());
    assert_eq!(h.focused().as_deref(), Some("Pair a new iPhone"));
    assert_eq!(h.key(Key::Enter), [HomeAction::OpenPairing]);
}

#[test]
fn a_long_press_presses_when_let_go() {
    // A finger held on the button for a second and a half, then lifted.
    let mut h = Harness::new(idle());
    let pos = h.target("Pair a new iPhone").center();
    let button = |pressed| Event::PointerButton {
        pos,
        button: PointerButton::Primary,
        pressed,
        modifiers: Modifiers::NONE,
    };
    let mut actions = h.frame(vec![Event::PointerMoved(pos), button(true)]);
    for _ in 0..15 {
        actions.extend(h.frame(Vec::new()));
    }
    assert!(actions.is_empty(), "{actions:?}");
    actions.extend(h.frame(vec![button(false), Event::PointerGone]));
    assert_eq!(actions, [HomeAction::OpenPairing]);
}

#[test]
fn pairing_without_bluetooth_has_no_pair_button() {
    let mut h = Harness::new(HomeModel {
        bluetooth: false,
        ..idle()
    });
    h.frame(Vec::new());
    assert!(!h.labels().iter().any(|l| l == "Pair a new iPhone"));
}

#[test]
fn host_screen_returns_to_carplay_or_disconnects() {
    let mut h = Harness::new(running(false));
    assert_eq!(h.click("Back to CarPlay"), [HomeAction::ReturnToCarPlay]);
    assert_eq!(h.click("Disconnect"), [HomeAction::Disconnect]);
    assert_eq!(h.key(Key::Escape), [HomeAction::ReturnToCarPlay]);
    // With keys only: focus "Back to CarPlay", move right to "Disconnect".
    let mut h = Harness::new(running(false));
    h.key(Key::ArrowDown);
    assert_eq!(h.focused().as_deref(), Some("Back to CarPlay"));
    h.key(Key::ArrowRight);
    assert_eq!(h.focused().as_deref(), Some("Disconnect"));
    assert_eq!(h.key(Key::Enter), [HomeAction::Disconnect]);
}

#[test]
fn escape_on_the_waiting_screen_does_nothing() {
    let mut h = Harness::new(idle());
    assert!(h.key(Key::Escape).is_empty());
    let mut h = Harness::new(running(true));
    assert!(h.key(Key::Escape).is_empty());
    assert_eq!(h.click("Disconnect"), [HomeAction::Disconnect]);
}

#[test]
fn forget_asks_first() {
    let mut h = Harness::new(idle());
    assert!(h.click("Anna's iPhone").is_empty());
    assert_eq!(h.home.page(), &Page::Phone("AA:BB:CC:DD:EE:01".into()));
    assert!(h.click("Forget this iPhone").is_empty());
    assert!(h.click("Cancel").is_empty());
    assert!(h.click("Forget this iPhone").is_empty());
    assert_eq!(
        h.click("Forget"),
        [HomeAction::Forget("AA:BB:CC:DD:EE:01".into())]
    );
    assert_eq!(h.home.page(), &Page::Home);
}

#[test]
fn forget_with_keys_keeps_the_focus_on_its_buttons() {
    let mut h = Harness::new(idle());
    h.home.set_page(Page::Phone("AA:BB:CC:DD:EE:01".into()));
    h.frame(Vec::new());
    h.key(Key::ArrowDown);
    assert_eq!(h.focused().as_deref(), Some("Forget this iPhone"));
    // The confirmation's own button takes the focus, not Back.
    assert!(h.key(Key::Enter).is_empty());
    assert_eq!(h.focused().as_deref(), Some("Forget"));
    h.key(Key::ArrowRight);
    assert_eq!(h.focused().as_deref(), Some("Cancel"));
    assert!(h.key(Key::Enter).is_empty());
    h.frame(Vec::new());
    assert_eq!(h.focused().as_deref(), Some("Forget this iPhone"));
    h.key(Key::Enter);
    assert_eq!(
        h.key(Key::Enter),
        [HomeAction::Forget("AA:BB:CC:DD:EE:01".into())]
    );
}

#[test]
fn a_held_enter_presses_once() {
    let enter = |repeat| Event::Key {
        key: Key::Enter,
        physical_key: None,
        pressed: true,
        repeat,
        modifiers: Modifiers::NONE,
    };
    // Held on "Forget this iPhone": the confirmation it opens stays unanswered.
    let mut h = Harness::new(idle());
    h.home.set_page(Page::Phone("AA:BB:CC:DD:EE:01".into()));
    h.frame(Vec::new());
    h.key(Key::ArrowDown);
    let mut actions = h.frame(vec![enter(false)]);
    for _ in 0..10 {
        actions.extend(h.frame(vec![enter(true)]));
    }
    assert!(actions.is_empty(), "{actions:?}");
    assert_eq!(h.home.page(), &Page::Phone("AA:BB:CC:DD:EE:01".into()));
    assert!(h.home.confirm_forget);
    // Held on Save: the main page's main control, which takes the focus next, stays
    // unpressed.
    let mut h = Harness::new(idle());
    h.home.set_page(Page::Settings);
    h.home.draft = Some(Draft {
        from: Settings::default(),
        edited: Settings {
            name: "Van".into(),
            ..Settings::default()
        },
    });
    h.frame(Vec::new());
    for _ in 0..4 {
        match h.focused().as_deref() {
            Some("Save") => break,
            Some("Back") => h.key(Key::ArrowRight),
            _ => h.key(Key::ArrowUp),
        };
    }
    assert_eq!(h.focused().as_deref(), Some("Save"));
    let mut actions = h.frame(vec![enter(false)]);
    for _ in 0..10 {
        actions.extend(h.frame(vec![enter(true)]));
    }
    assert_eq!(h.home.page(), &Page::Home);
    assert!(
        matches!(actions.as_slice(), [HomeAction::SaveSettings(_)]),
        "{actions:?}"
    );
}

#[test]
fn a_held_escape_goes_back_once() {
    let escape = |pressed, repeat| Event::Key {
        key: Key::Escape,
        physical_key: None,
        pressed,
        repeat,
        modifiers: Modifiers::NONE,
    };
    // Held on Settings with CarPlay behind it: back to the main page, not on to CarPlay.
    let mut h = Harness::new(running(false));
    h.home.set_page(Page::Settings);
    h.frame(Vec::new());
    let mut actions = h.frame(vec![escape(true, false)]);
    for _ in 0..10 {
        actions.extend(h.frame(vec![escape(true, true)]));
    }
    assert!(actions.is_empty(), "{actions:?}");
    assert_eq!(h.home.page(), &Page::Home);
    // Let go and held again on the main page: back to CarPlay, asked for once.
    h.frame(vec![escape(false, false)]);
    let mut actions = h.frame(vec![escape(true, false)]);
    for _ in 0..10 {
        actions.extend(h.frame(vec![escape(true, true)]));
    }
    assert_eq!(actions, [HomeAction::ReturnToCarPlay]);
}

#[test]
fn ctrl_minus_leaves_the_scale_alone() {
    // The platforms map touches with the scale they pass in; SDL sends Ctrl as egui's
    // command key, which egui would take for its zoom.
    let mut h = Harness::new(idle());
    h.key_with(Key::Minus, Modifiers::CTRL | Modifiers::COMMAND);
    assert!((h.ctx.zoom_factor() - 1.0).abs() < f32::EPSILON);
    assert!((h.ctx.pixels_per_point() - 1.0).abs() < f32::EPSILON);
}

#[test]
fn a_forgotten_phone_closes_its_page() {
    let mut h = Harness::new(idle());
    h.click("Anna's iPhone");
    h.model.phones.clear();
    h.frame(Vec::new());
    assert_eq!(h.home.page(), &Page::Home);
}

#[test]
fn settings_edit_with_the_on_screen_keyboard_and_save() {
    let mut h = Harness::new(idle());
    h.click("Settings");
    assert_eq!(h.home.page(), &Page::Settings);
    // The name, the screen size and the language; nothing else to set up. Then Restart.
    assert_eq!(
        h.labels(),
        ["Back", "Save", "Name", "Screen size", "Language", "Restart"]
    );
    // Nothing changed yet: Save is disabled.
    assert!(h.click("Save").is_empty());
    h.click("Name");
    assert_eq!(h.home.page(), &Page::Edit(TextField::Name));
    for _ in 0.."CarPlay".len() {
        h.click("Delete");
    }
    // An empty name turns Shift on; letters after the first are lower case.
    h.click("M");
    h.click("y");
    h.click("Space");
    h.click("123");
    h.click("1");
    h.click("Done");
    assert_eq!(h.home.page(), &Page::Settings);
    let actions = h.click("Save");
    let expected = Settings {
        name: "My 1".into(),
        ..Settings::default()
    };
    assert_eq!(actions, [HomeAction::SaveSettings(expected)]);
    assert_eq!(h.home.page(), &Page::Home);
}

#[test]
fn settings_that_change_while_their_page_is_open_show_as_they_are() {
    // Settings opened again while a save is taking effect (the Linux receiver restarts Wi-Fi
    // and Bluetooth first): the model then brings the saved settings. What was not changed
    // here follows them, and nothing shows as unsaved.
    let mut h = Harness::new(idle());
    h.home.set_page(Page::Settings);
    h.frame(Vec::new());
    h.model.settings.name = "Van".into();
    h.frame(Vec::new());
    assert!(h.text.contains("\nVan\n"), "{}", h.text);
    assert!(!h.text.contains("Saving restarts"), "{}", h.text);
    assert!(h.click("Save").is_empty(), "nothing to save");
    // A size chosen here stays chosen when the name changes under it; saving keeps both.
    h.click("Screen size");
    h.click("HD");
    h.model.settings.name = "Bus".into();
    h.frame(Vec::new());
    let actions = h.click("Save");
    let [HomeAction::SaveSettings(saved)] = actions.as_slice() else {
        panic!("{actions:?}");
    };
    assert_eq!(saved.name, "Bus");
    assert_eq!(
        saved.screen,
        Some(ScreenSize {
            width: 1280,
            height: 720
        })
    );
    assert!(!saved.screen_automatic);
}

#[test]
fn shift_turned_off_on_an_empty_name_stays_off() {
    let mut model = idle();
    model.settings.name.clear();
    let mut h = Harness::new(model);
    h.home.set_page(Page::Edit(TextField::Name));
    h.frame(Vec::new());
    // Empty: Shift is on, and pressing it turns it off for a lower-case first letter.
    assert!(h.home.keyboard.shift);
    h.click("Shift");
    assert!(!h.home.keyboard.shift);
    h.click("e");
    h.click("c");
    // Deleting back to empty turns it on again.
    h.click("Delete");
    h.click("Delete");
    assert!(h.home.keyboard.shift);
    h.click("Shift");
    h.click("e");
    h.click("v");
    h.click("Done");
    let actions = h.click("Save");
    let [HomeAction::SaveSettings(saved)] = actions.as_slice() else {
        panic!("{actions:?}");
    };
    assert_eq!(saved.name, "ev");
}

#[test]
fn an_empty_name_cannot_be_saved() {
    let mut h = Harness::new(idle());
    h.home.set_page(Page::Edit(TextField::Name));
    h.frame(Vec::new());
    for _ in 0.."CarPlay".len() {
        h.click("Delete");
    }
    assert!(h.click("Done").is_empty());
    assert_eq!(h.home.page(), &Page::Edit(TextField::Name));
    // Escape drops the edit.
    h.key(Key::Escape);
    assert_eq!(h.home.page(), &Page::Settings);
    h.click("Back");
    assert_eq!(h.home.page(), &Page::Home);
}

#[test]
fn a_physical_keyboard_types_into_the_field() {
    let mut model = idle();
    model.settings.name.clear();
    let mut h = Harness::new(model);
    h.home.set_page(Page::Edit(TextField::Name));
    h.frame(Vec::new());
    assert!(
        h.labels().iter().any(|l| l == "Delete"),
        "on-screen keyboard"
    );
    let typed = [
        Event::Key {
            key: Key::C,
            physical_key: None,
            pressed: true,
            repeat: false,
            modifiers: Modifiers::SHIFT,
        },
        Event::Text("Car Net".into()),
    ];
    h.frame(typed.to_vec());
    h.frame(Vec::new());
    assert!(!h.labels().iter().any(|l| l == "Delete"), "keyboard hidden");
    assert!(h.home.wants_text_input());
    h.key(Key::Enter);
    assert_eq!(h.home.page(), &Page::Settings);
    let actions = h.click("Save");
    let [HomeAction::SaveSettings(saved)] = actions.as_slice() else {
        panic!("{actions:?}");
    };
    assert_eq!(saved.name, "Car Net");
}

#[test]
fn space_presses_the_focused_key_and_keeps_the_on_screen_keyboard() {
    // A remote whose OK is Space: SDL (its text input is on) and Android send the space it
    // types with it.
    let space = |pressed| Event::Key {
        key: Key::Space,
        physical_key: None,
        pressed,
        repeat: false,
        modifiers: Modifiers::NONE,
    };
    let mut h = Harness::new(idle());
    h.home.set_page(Page::Edit(TextField::Name));
    h.frame(Vec::new());
    h.key(Key::ArrowDown);
    assert_eq!(h.focused().as_deref(), Some("q"));
    h.frame(vec![space(true), Event::Text(" ".into()), space(false)]);
    h.frame(Vec::new());
    assert!(has(&h, "Delete"), "on-screen keyboard");
    assert!(!h.home.wants_text_input());
    assert_eq!(h.home.edit.as_deref(), Some("CarPlayq"));
}

#[test]
fn tapping_the_field_brings_the_on_screen_keyboard_back() {
    let mut model = idle();
    model.settings.name.clear();
    let mut h = Harness::new(model);
    h.home.set_physical_keyboard(true);
    h.home.set_page(Page::Edit(TextField::Name));
    h.frame(vec![Event::Text("Van".into())]);
    h.frame(Vec::new());
    assert!(!h.labels().iter().any(|l| l == "Delete"), "keyboard hidden");
    let field = h
        .ctx
        .read_response(Id::unique(EDIT_ID))
        .expect("text field")
        .rect;
    let pos = field.center();
    h.frame(vec![
        Event::PointerMoved(pos),
        Event::PointerButton {
            pos,
            button: PointerButton::Primary,
            pressed: true,
            modifiers: Modifiers::NONE,
        },
    ]);
    h.frame(vec![Event::PointerButton {
        pos,
        button: PointerButton::Primary,
        pressed: false,
        modifiers: Modifiers::NONE,
    }]);
    assert!(
        h.labels().iter().any(|l| l == "Delete"),
        "on-screen keyboard back"
    );
    assert!(!h.home.wants_text_input());
    h.click("Done");
    let actions = h.click("Save");
    let [HomeAction::SaveSettings(saved)] = actions.as_slice() else {
        panic!("{actions:?}");
    };
    assert_eq!(saved.name, "Van", "typed text kept");
}

#[test]
fn screen_size_is_chosen_from_a_list_or_left_automatic() {
    let mut h = Harness::new(idle());
    h.home.set_page(Page::Settings);
    h.frame(Vec::new());
    h.click("Screen size");
    assert_eq!(h.home.page(), &Page::ScreenSize);
    h.click("Extra wide");
    assert_eq!(h.home.page(), &Page::Settings);
    let actions = h.click("Save");
    let [HomeAction::SaveSettings(saved)] = actions.as_slice() else {
        panic!("{actions:?}");
    };
    assert_eq!(
        saved.screen,
        Some(ScreenSize {
            width: 1920,
            height: 720
        })
    );
    assert!(!saved.screen_automatic);

    // A size the receiver picked: Automatic is chosen; choosing a size turns it off and
    // Automatic turns it back on, with the receiver's size.
    let mut model = idle();
    model.settings.screen_automatic = true;
    let mut h = Harness::new(model);
    h.home.set_page(Page::ScreenSize);
    h.frame(Vec::new());
    h.click("HD");
    h.click("Screen size");
    h.click("Automatic");
    assert_eq!(h.home.page(), &Page::Settings);
    assert!(h.click("Save").is_empty(), "back where it started");
}

#[test]
fn the_language_is_chosen_from_a_list_and_saving_it_restarts_nothing() {
    // The labels come from the catalogs, so the test holds however they are translated.
    let tr = |language: Language, key: &str| crate::i18n::text(language, key, &[]);
    // A label shown in whichever language the screen is in at that moment.
    let any = |h: &Harness, key: &str| {
        let labels = h.labels();
        Language::ALL
            .iter()
            .map(|&l| tr(l, key))
            .find(|label| labels.contains(label))
            .unwrap_or_else(|| panic!("no {key} among {labels:?}"))
    };
    let restart_note = |h: &Harness| {
        Language::ALL
            .iter()
            .any(|&l| h.shown.contains(&tr(l, "settings.restart-note")))
    };

    let mut model = idle();
    model.system_language = Language::Japanese;
    let mut h = Harness::new(model);
    h.home.set_page(Page::Settings);
    h.frame(Vec::new());
    let value = crate::i18n::text(
        Language::Japanese,
        "settings.language.automatic-value",
        &[("language", Arg::Text("日本語".into()))],
    );
    assert!(h.shown.contains(&value), "{}", h.shown);
    h.click(&tr(Language::Japanese, "settings.language.title"));
    assert_eq!(h.home.page(), &Page::Language);
    // Automatic (the system's language under it), then each language by its own name.
    let names: Vec<&str> = Language::ALL.iter().map(|l| l.name()).collect();
    let back = tr(Language::Japanese, "button.back");
    let labels = h.labels();
    let rows: Vec<&str> = labels
        .iter()
        .map(String::as_str)
        .filter(|l| *l != back)
        .collect();
    assert_eq!(
        rows[0],
        tr(Language::Japanese, "settings.language.automatic")
    );
    assert_eq!(rows[1..], names[..]);
    assert!(h.shown.contains("日本語"), "{}", h.shown);
    h.click("Français");
    assert_eq!(h.home.page(), &Page::Settings);
    assert!(h.shown.contains("Français"), "{}", h.shown);
    // Saving it applies at once: no note that Wi-Fi and Bluetooth restart.
    assert!(!restart_note(&h), "{}", h.shown);
    let save = any(&h, "button.save");
    let actions = h.click(&save);
    let [HomeAction::SaveSettings(saved)] = actions.as_slice() else {
        panic!("{actions:?}");
    };
    assert_eq!(saved.language, LanguageSetting::Chosen(Language::French));
    assert!(!saved.restarts(&h.model.settings));
    assert!(
        Settings {
            name: "Van".into(),
            ..saved.clone()
        }
        .restarts(&h.model.settings)
    );

    // With the language and the name changed, saving restarts, and the note says so.
    let mut h = Harness::new(idle());
    h.home.set_page(Page::Language);
    h.frame(Vec::new());
    h.click("Русский");
    h.home.draft.as_mut().unwrap().edited.name = "Van".into();
    h.frame(Vec::new());
    assert!(restart_note(&h), "{}", h.shown);

    // Back to Automatic.
    let mut model = idle();
    model.settings.language = LanguageSetting::Chosen(Language::Spanish);
    let mut h = Harness::new(model);
    assert_eq!(h.model.language(), Language::Spanish);
    h.home.set_page(Page::Language);
    h.frame(Vec::new());
    assert_eq!(h.focused(), None);
    h.click(&tr(Language::Spanish, "settings.language.automatic"));
    let save = any(&h, "button.save");
    let actions = h.click(&save);
    let [HomeAction::SaveSettings(saved)] = actions.as_slice() else {
        panic!("{actions:?}");
    };
    assert_eq!(saved.language, LanguageSetting::Automatic);
}

#[test]
fn a_new_language_shows_at_once_and_keeps_the_page() {
    // The language changes under an open page (the save took effect): the page stays.
    let mut h = Harness::new(idle());
    h.home.set_page(Page::Settings);
    h.frame(Vec::new());
    h.model.settings.language = LanguageSetting::Chosen(Language::Japanese);
    h.frame(Vec::new());
    h.frame(Vec::new());
    assert_eq!(h.home.page(), &Page::Settings);
    assert!(h.shown.contains("日本語"), "{}", h.shown);
    assert_eq!(h.model.language(), Language::Japanese);
}

fn has(h: &Harness, label: &str) -> bool {
    h.labels().iter().any(|l| l == label)
}

fn finding(id: &str, fixable: bool, technical: &str) -> Finding {
    Finding {
        id: id.into(),
        title: Text::plain(format!("{id} is wrong")),
        detail: Text::plain("What to do."),
        fixable,
        technical: technical.into(),
    }
}

#[test]
fn problems_show_with_fix() {
    let mut h = Harness::new(HomeModel {
        findings: vec![finding("a", false, ""), finding("b", true, "")],
        ..idle()
    });
    assert_eq!(h.click("Fix"), [HomeAction::FixProblems]);
    h.click("a is wrong");
    assert_eq!(h.home.page(), &Page::Problems);
    // The fixable problem has its own Fix.
    assert_eq!(h.click("Fix"), [HomeAction::FixProblems]);
    // Fixed: the page closes itself.
    h.model.findings.clear();
    h.frame(Vec::new());
    assert_eq!(h.home.page(), &Page::Home);
    // Nothing fixable: no Fix button.
    let mut h = Harness::new(HomeModel {
        findings: vec![finding("a", false, "")],
        ..idle()
    });
    h.frame(Vec::new());
    assert!(!has(&h, "Fix"));
}

#[test]
fn the_page_goes_on_below_the_banner_with_or_without_fix() {
    // Fix sits in the middle of the banner: what follows must still start below the banner.
    let below = |fixable: bool| {
        let mut h = Harness::new(HomeModel {
            findings: vec![finding("a", fixable, "")],
            ..idle()
        });
        h.frame(Vec::new());
        assert_eq!(has(&h, "Fix"), fixable);
        h.target("Pair a new iPhone").top() - h.target("a is wrong").bottom()
    };
    assert!(below(false) > 0.0);
    assert_eq!(below(true), below(false));
}

/// Something done to the screen before a frame is looked at.
type Setup<'a> = &'a dyn Fn(&mut Harness);

/// The primary buttons the last frame drew, top to bottom.
fn primaries(h: &Harness) -> Vec<(String, f32)> {
    let mut found: Vec<(String, f32)> = h
        .home
        .targets()
        .iter()
        .filter(|t| t.primary)
        .map(|t| (t.label.clone(), t.rect.top()))
        .collect();
    found.sort_by(|a, b| a.1.total_cmp(&b.1));
    found
}

#[test]
fn each_state_has_one_primary_button_for_what_it_is_about() {
    let fixable = |model: HomeModel| HomeModel {
        findings: vec![
            finding("a", false, ""),
            finding("b", true, ""),
            finding("c", true, ""),
        ],
        ..model
    };
    let waiting_for_fix = HomeModel {
        connection: Connection::Starting(Text::message("status.cannot-start-yet")),
        ..idle()
    };
    let changed = |h: &mut Harness| {
        h.home.draft = Some(Draft {
            from: h.model.settings.clone(),
            edited: Settings {
                name: "Van".into(),
                ..h.model.settings.clone()
            },
        });
    };
    let physical = |h: &mut Harness| h.home.set_physical_keyboard(true);
    let nothing = |_: &mut Harness| {};
    let edit = Page::Edit(TextField::Name);
    let cases: [(HomeModel, Page, Setup<'_>, Option<&str>); 15] = [
        // The status's own action leads; Fix in the banner beside it is secondary.
        (
            fixable(idle()),
            Page::Home,
            &nothing,
            Some("Pair a new iPhone"),
        ),
        (
            fixable(running(false)),
            Page::Home,
            &nothing,
            Some("Back to CarPlay"),
        ),
        (stopped(), Page::Home, &nothing, Some("Quit")),
        // Nothing else to do here: the receiver waits for the fix.
        (
            fixable(waiting_for_fix.clone()),
            Page::Home,
            &nothing,
            Some("Fix"),
        ),
        (waiting_for_fix, Page::Home, &nothing, None),
        (
            fixable(HomeModel {
                bluetooth: false,
                ..idle()
            }),
            Page::Home,
            &nothing,
            Some("Fix"),
        ),
        (
            fixable(pairing(Some(100), true)),
            Page::Home,
            &nothing,
            Some("Fix"),
        ),
        (fixable(code()), Page::Home, &nothing, Some("Fix")),
        (fixable(running(true)), Page::Home, &nothing, Some("Fix")),
        // The first Fix only: each fixes everything it can.
        (fixable(idle()), Page::Problems, &nothing, Some("Fix")),
        // The top bar's Done, with the on-screen keyboard (whose Done is a key) or without.
        (idle(), edit.clone(), &nothing, Some("Done")),
        (idle(), edit, &physical, Some("Done")),
        (idle(), Page::Settings, &changed, Some("Save")),
        // Save is off until something changes.
        (idle(), Page::Settings, &nothing, None),
        (
            running(false),
            Page::Phone("AA:BB:CC:DD:EE:01".into()),
            &nothing,
            None,
        ),
    ];
    for (model, page, setup, wanted) in cases {
        let mut h = Harness::new(model);
        h.home.set_page(page.clone());
        setup(&mut h);
        h.frame(Vec::new());
        let found = primaries(&h);
        let what = format!("{page:?} {:?}: {found:?}", h.model.connection);
        assert_eq!(found.first().map(|(l, _)| l.as_str()), wanted, "{what}");
        assert!(found.len() <= 1, "{what}");
    }
    // On the problems page it is the first problem's Fix that leads.
    let mut h = Harness::new(fixable(idle()));
    h.home.set_page(Page::Problems);
    h.frame(Vec::new());
    let fixes: Vec<&Target> = h
        .home
        .targets()
        .iter()
        .filter(|t| t.label == "Fix")
        .collect();
    assert_eq!(fixes.len(), 2);
    assert!(fixes[0].primary && !fixes[1].primary);
    assert!(fixes[0].rect.top() < fixes[1].rect.top());
}

#[test]
fn the_banner_shows_starred_words_as_the_problems_page_does() {
    // Android's words: the button to choose, in semibold.
    let nearby = Finding {
        id: "nearby".into(),
        title: Text::plain("Nearby devices is off"),
        detail: Text::plain(
            "Your iPhone can\u{2019}t pair or connect without it. Press Fix, then choose *Allow*.",
        ),
        fixable: true,
        technical: "android.permission.BLUETOOTH_CONNECT".into(),
    };
    let shown = "Your iPhone can\u{2019}t pair or connect without it. Press Fix, then choose \
                 Allow.\n";
    let mut h = Harness::new(HomeModel {
        findings: vec![nearby],
        ..idle()
    });
    // Wide enough for the whole line in the banner.
    h.size = vec2(1280.0, 480.0);
    h.frame(Vec::new());
    assert!(h.shown.contains(shown), "{}", h.shown);
    h.home.set_page(Page::Problems);
    h.frame(Vec::new());
    assert!(h.shown.contains(shown), "{}", h.shown);
}

#[test]
fn technical_details_open_and_close() {
    let mut h = Harness::new(HomeModel {
        findings: vec![
            finding("a", false, "error: no such device wlan9"),
            finding("b", true, ""),
        ],
        ..idle()
    });
    h.home.set_page(Page::Problems);
    h.frame(Vec::new());
    // Only a problem with technical text has Details.
    assert!(has(&h, "Details: a is wrong"));
    assert!(!has(&h, "Details: b is wrong"));
    let before = h.target("Fix").top();
    assert!(h.click("Details: a is wrong").is_empty());
    // The details push the next problem down.
    assert!(h.target("Fix").top() > before + 20.0);
    h.click("Details: a is wrong");
    assert!((h.target("Fix").top() - before).abs() < 0.5);
    h.home.open_details("a");
    h.frame(Vec::new());
    assert!(h.target("Fix").top() > before + 20.0);
}

#[test]
fn details_opened_with_keys_scroll_into_view() {
    // Two problems fill the page at 480 points; the last one's details open below the
    // fold, where a knob cannot scroll (the list holds controls, so it is no focus stop).
    let mut setup = finding("setup", true, "carplay is missing CAP_NET_ADMIN.");
    setup.detail = Text::message("finding.needs-setup.detail");
    let model = HomeModel {
        findings: vec![setup, network_fallback()],
        ..idle()
    };
    let details = "Details: CarPlay uses this computer\u{2019}s network";
    let tab_to_details = |h: &mut Harness| {
        for _ in 0..8 {
            if h.focused().as_deref() == Some(details) {
                break;
            }
            h.key(Key::Tab);
            // `focused` compares last frame's rects: one more frame after a scroll.
            h.frame(Vec::new());
        }
        assert_eq!(h.focused().as_deref(), Some(details));
    };
    let mut h = Harness::new(model.clone());
    h.home.open_details("setup");
    h.home.set_page(Page::Problems);
    h.frame(Vec::new());
    tab_to_details(&mut h);
    assert!(!h.text.contains("wlan0 is on 6 GHz."));
    h.key(Key::Enter);
    h.frame(Vec::new());
    assert!(h.shown.contains("wlan0 is on 6 GHz."), "{}", h.shown);
    assert!(h.shown.contains("Hide details"), "{}", h.shown);
    h.frame(Vec::new());
    assert_eq!(h.focused().as_deref(), Some(details));
    // Already open (the page keeps them open between visits): they come into view with
    // the button when it takes the focus.
    let mut h = Harness::new(model);
    h.home.open_details("setup");
    h.home.open_details("network-fallback");
    h.home.set_page(Page::Problems);
    h.frame(Vec::new());
    tab_to_details(&mut h);
    assert!(h.shown.contains("wlan0 is on 6 GHz."), "{}", h.shown);
}

#[test]
fn keys_bring_text_before_the_first_control_and_after_the_last_into_view() {
    let mut setup = finding(
        "setup",
        true,
        "carplay is missing CAP_NET_ADMIN, CAP_NET_RAW.",
    );
    setup.title = Text::message("finding.needs-setup.title");
    setup.detail = Text::message("finding.needs-setup.detail");
    let mut no_bluetooth = finding("no-bluetooth", false, "");
    no_bluetooth.title = Text::plain("This device has no Bluetooth");
    no_bluetooth.detail = Text::plain("New iPhones can\u{2019}t pair.");
    let last = "Details: CarPlay uses this computer\u{2019}s network";
    let focus = |h: &mut Harness, label: &str, modifiers: Modifiers| {
        for _ in 0..8 {
            if h.focused().as_deref() == Some(label) {
                break;
            }
            h.key_with(Key::Tab, modifiers);
            // `focused` compares last frame's rects: two more frames after a scroll.
            h.frame(Vec::new());
            h.frame(Vec::new());
        }
        assert_eq!(h.focused().as_deref(), Some(label));
    };
    // The last control brings the problem with no buttons after it along.
    let mut h = Harness::new(HomeModel {
        findings: vec![setup.clone(), network_fallback(), no_bluetooth],
        ..idle()
    });
    h.home.set_page(Page::Problems);
    h.frame(Vec::new());
    focus(&mut h, last, Modifiers::NONE);
    assert!(
        h.shown
            .contains("This device has no Bluetooth\nNew iPhones can\u{2019}t pair."),
        "{}",
        h.shown
    );
    // Back up from the last problem, the first control brings the first problem's title and
    // explanation back.
    let mut h = Harness::new(HomeModel {
        findings: vec![setup, network_fallback()],
        ..idle()
    });
    h.home.open_details("setup");
    h.home.set_page(Page::Problems);
    h.frame(Vec::new());
    focus(&mut h, last, Modifiers::NONE);
    assert!(
        !h.shown.contains("CarPlay needs a one-time setup"),
        "{}",
        h.shown
    );
    focus(&mut h, "Fix", Modifiers::SHIFT);
    assert!(
        h.shown
            .contains("CarPlay needs a one-time setup\nIt needs permission"),
        "{}",
        h.shown
    );
}

/// Eight paired phones: more than the main page shows at 480 points.
fn eight_phones() -> HomeModel {
    let mut model = idle();
    for i in 2..9 {
        model.phones.push(phone(
            &format!("Phone {i}"),
            &format!("AA:BB:CC:DD:EE:0{i}"),
            false,
        ));
    }
    model
}

#[test]
fn focus_scrolls_a_list_without_animation() {
    // The list scrolls as the focus moves down it, and back up when the focus comes round
    // to the first phone again, each time to where it stays.
    let mut h = Harness::new(eight_phones());
    let mut offsets = Vec::new();
    let mut seen = Vec::new();
    for _ in 0..14 {
        h.key(Key::Tab);
        let offset = h.scrolled("home-side").offset;
        for _ in 0..3 {
            h.frame(Vec::new());
            assert_eq!(h.scrolled("home-side").offset, offset, "{:?}", h.focused());
        }
        offsets.push(offset);
        seen.push(h.focused().unwrap_or_default());
    }
    assert!(seen.iter().any(|l| l == "Phone 8"), "{seen:?}");
    let max = h.scrolled("home-side").max;
    assert!(max > 100.0 && offsets.contains(&max), "{max} {offsets:?}");
    assert!(offsets.iter().rev().any(|&o| o < max / 2.0), "{offsets:?}");
}

#[test]
fn arrow_keys_scroll_the_focused_control_into_view() {
    // A D-pad moves the focus between frames, which egui does not count as gaining it.
    let mut h = Harness::new(eight_phones());
    let step = |h: &mut Harness, key| {
        h.key(key);
        // `focused` compares last frame's rects: two more frames after a scroll.
        h.frame(Vec::new());
        h.frame(Vec::new());
        let focused = h.focused().unwrap_or_default();
        assert!(
            h.shown.contains(&focused),
            "{focused:?} out of view: {}",
            h.shown
        );
    };
    step(&mut h, Key::ArrowDown);
    step(&mut h, Key::ArrowRight);
    for _ in 0..8 {
        step(&mut h, Key::ArrowDown);
    }
    assert_eq!(h.focused().as_deref(), Some("Phone 8"));
    for _ in 0..8 {
        step(&mut h, Key::ArrowUp);
    }
    assert_eq!(h.focused().as_deref(), Some("Settings"));
}

#[test]
fn quit_is_offered_only_when_asked() {
    let mut h = Harness::new(idle());
    h.home.set_page(Page::Settings);
    h.frame(Vec::new());
    assert!(!has(&h, "Quit"));
    let mut h = Harness::new(HomeModel {
        can_quit: true,
        ..idle()
    });
    h.home.set_page(Page::Settings);
    h.frame(Vec::new());
    // Words true on Linux (a window) and on Android (an app).
    assert!(
        h.text.contains("Stops CarPlay until you start it again.\n"),
        "{}",
        h.text
    );
    assert_eq!(h.click("Quit"), [HomeAction::Quit]);
}

#[test]
fn restart_is_offered_on_every_device_directly_above_quit() {
    // Also where Quit is not offered.
    let mut h = Harness::new(idle());
    h.home.set_page(Page::Settings);
    h.frame(Vec::new());
    assert!(!has(&h, "Quit"));
    assert_eq!(h.labels().last().map(String::as_str), Some("Restart"));
    // Words true on Linux (the program starts again) and on Android (the service does).
    assert!(
        h.text.contains(
            "Stops CarPlay and starts it again. A connected iPhone reconnects by itself.\n"
        ),
        "{}",
        h.text
    );
    assert_eq!(h.click("Restart"), [HomeAction::Restart]);
    // The main page shows it stopping and starting.
    assert_eq!(h.home.page(), &Page::Home);

    // With Quit: the last two rows, Restart first, in the same style and nothing between.
    let mut h = Harness::new(android());
    h.size = vec2(800.0, 900.0);
    h.home.set_page(Page::Settings);
    h.frame(Vec::new());
    h.frame(Vec::new());
    let labels = h.labels();
    assert_eq!(
        labels[labels.len() - 2..],
        ["Restart", "Quit"],
        "{labels:?}"
    );
    let (restart, quit) = (h.target("Restart"), h.target("Quit"));
    assert_eq!(
        (restart.left(), restart.width()),
        (quit.left(), quit.width())
    );
    assert_eq!(restart.height(), quit.height());
    assert!(restart.height() >= size::MIN_TARGET);
    // As far apart as the rows above them.
    let between = quit.top() - restart.bottom();
    let rows = h.target("Screen size").top() - h.target("Name").bottom();
    assert!((between - rows).abs() < 0.5, "{between} {rows}");
    assert_eq!(h.click("Restart"), [HomeAction::Restart]);
    assert_eq!(h.home.page(), &Page::Home);

    // 480 points tall, Android's rows scroll: the keys bring both into view, Up from Quit
    // reaches Restart, and Enter presses it.
    let mut h = Harness::new(android());
    h.home.set_page(Page::Settings);
    h.frame(Vec::new());
    for _ in 0..8 {
        if h.focused().as_deref() == Some("Quit") {
            break;
        }
        h.key(Key::ArrowDown);
    }
    let safe = Rect::from_min_size(Pos2::ZERO, h.size).shrink2(h.size * 0.05 - vec2(0.01, 0.01));
    for label in ["Quit", "Restart"] {
        // `focused` compares last frame's rects: two more frames after a scroll.
        h.frame(Vec::new());
        h.frame(Vec::new());
        assert_eq!(h.focused().as_deref(), Some(label));
        assert!(safe.contains_rect(h.target(label)), "{label}");
        if label == "Quit" {
            h.key(Key::ArrowUp);
        }
    }
    assert_eq!(h.key(Key::Enter), [HomeAction::Restart]);
}

/// Android: the platform picks the Wi-Fi network, and its own page holds the device report.
fn android() -> HomeModel {
    HomeModel {
        can_quit: true,
        platform_settings: Some(Text::message("settings.platform.device-report")),
        ..running(false)
    }
}

#[test]
fn the_device_is_a_car_unless_the_model_names_it() {
    let mut h = Harness::new(idle());
    assert!(
        h.text
            .contains("New iPhones can find this car only for 3 minutes after you press it."),
        "{}",
        h.text
    );
    let tv = HomeModel {
        device: Device::Tv,
        ..idle()
    };
    let pages = [
        (
            Page::Home,
            "New iPhones can find this TV only for 3 minutes",
        ),
        (Page::Settings, "What iPhones call this TV."),
        (
            Page::Edit(TextField::Name),
            "iPhones show this name for this TV.",
        ),
        (
            Page::Phone("AA:BB:CC:DD:EE:01".into()),
            "This TV forgets the iPhone.",
        ),
    ];
    for (page, wanted) in pages {
        h = Harness::new(tv.clone());
        h.home.set_page(page.clone());
        h.frame(Vec::new());
        assert!(h.text.contains(wanted), "{page:?}: {}", h.text);
        assert!(!h.text.contains(" car"), "{page:?}: {}", h.text);
    }
}

#[test]
fn pairing_names_what_iphones_list_and_the_title_keeps_the_receiver_name() {
    let model = HomeModel {
        receiver_name: "My Car".into(),
        connection: Connection::Pairing {
            seconds_left: Some(170),
        },
        pairing_name: Some("Pixel Tablet".into()),
        ..HomeModel::default()
    };
    let h = Harness::new(model.clone());
    assert!(h.text.contains("My Car\n"), "{}", h.text);
    assert!(
        h.text
            .contains("Tap \u{201c}Pixel Tablet\u{201d} under Available Cars."),
        "{}",
        h.text
    );
    assert!(
        h.text
            .contains("Don\u{2019}t see \u{201c}Pixel Tablet\u{201d}?")
    );
    assert!(
        h.text
            .contains("iPhones nearby can find \u{201c}Pixel Tablet\u{201d}")
    );
    let h = Harness::new(HomeModel {
        pairing_name: None,
        ..model
    });
    assert!(
        h.text
            .contains("Tap \u{201c}My Car\u{201d} under Available Cars."),
        "{}",
        h.text
    );
}

#[test]
fn system_fonts_are_looked_at_only_for_text_plex_cannot_show() {
    let mut h = Harness::new(HomeModel {
        findings: vec![finding("a", true, "error: no such device wlan9")],
        can_quit: true,
        ..running(false)
    });
    // A context of its own, so the fonts are installed with the system's behind them.
    h.ctx = Context::default();
    let dir = std::env::temp_dir().join(format!("carplay-ui-no-fonts-{}", std::process::id()));
    h.home.set_system_fonts(SystemFonts::in_dirs(vec![dir]));
    let listed = |h: &Harness| h.home.fonts.as_ref().is_some_and(|f| f.listed());
    // Every page in Latin script (curly quotes, "×", the ellipsis included): Plex has it all,
    // so the font directories are not even listed.
    for page in [
        Page::Home,
        Page::Settings,
        Page::Edit(TextField::Name),
        Page::ScreenSize,
        Page::Phone("AA:BB:CC:DD:EE:01".into()),
        Page::Problems,
    ] {
        h.home.set_page(page.clone());
        h.frame(Vec::new());
        h.frame(Vec::new());
        assert!(!listed(&h), "{page:?}");
    }
    // A default Korean iPhone name: no catalog is Korean, so the embedded fonts never carry
    // Hangul and the system's are looked for (none here, so it stays boxes).
    h.home.set_page(Page::Home);
    h.model.phones[0].name = "\u{c548}\u{b098}\u{c758} iPhone".into();
    h.frame(Vec::new());
    h.frame(Vec::new());
    assert!(listed(&h));
}

#[test]
fn names_keep_their_asterisks() {
    // The receiver's name and the iPhone's are the users' own; an asterisk in one is shown,
    // not taken for the start of semibold words.
    let h = Harness::new(HomeModel {
        receiver_name: "*Van*".into(),
        connection: Connection::Pairing {
            seconds_left: Some(100),
        },
        ..HomeModel::default()
    });
    for line in [
        "Tap \u{201c}*Van*\u{201d} under Available Cars.\n",
        "iPhones nearby can find \u{201c}*Van*\u{201d} until the time runs out.\n",
    ] {
        assert!(h.text.contains(line), "{line:?} in {}", h.text);
    }
    let mut h = Harness::new(HomeModel {
        receiver_name: "Van*".into(),
        connection: Connection::CarPlay {
            phone: "Bob*".into(),
            in_front: false,
        },
        phones: vec![phone("Bob*", "AA:BB:CC:DD:EE:01", true)],
        ..HomeModel::default()
    });
    assert!(h.text.contains("Bob* is connected.\n"), "{}", h.text);
    h.home.set_page(Page::Phone("AA:BB:CC:DD:EE:01".into()));
    h.frame(Vec::new());
    assert!(
        h.text
            .contains("remove \u{201c}Van*\u{201d} under Settings > General > CarPlay."),
        "{}",
        h.text
    );
}

#[test]
fn the_platform_page_has_a_row_where_the_platform_offers_one() {
    let mut h = Harness::new(idle());
    h.home.set_page(Page::Settings);
    h.frame(Vec::new());
    assert!(!has(&h, "Device report"));
    let mut h = Harness::new(android());
    h.home.set_page(Page::Settings);
    h.frame(Vec::new());
    assert_eq!(h.click("Device report"), [HomeAction::OpenPlatformSettings]);
    assert_eq!(
        h.home.page(),
        &Page::Settings,
        "stays for when the user comes back"
    );
}

fn pairing(seconds_left: Option<u32>, phones: bool) -> HomeModel {
    HomeModel {
        connection: Connection::Pairing { seconds_left },
        phones: if phones { idle().phones } else { Vec::new() },
        ..HomeModel::default()
    }
}

fn code() -> HomeModel {
    HomeModel {
        connection: Connection::PairingCode {
            code: "482913".into(),
        },
        ..idle()
    }
}

#[test]
fn the_code_card_says_where_to_tap_pair_first() {
    // Linux confirms by itself: only the iPhone asks.
    let h = Harness::new(code());
    assert!(
        h.text
            .contains("Make sure your iPhone shows the same code, then tap Pair there."),
        "{}",
        h.text
    );
    // Android asks in its own dialog too: there first.
    let h = Harness::new(HomeModel {
        confirm_code_here: true,
        device: Device::Tv,
        ..code()
    });
    assert!(
        h.text.contains(
            "Tap Pair on this TV first. Then make sure your iPhone shows the same code, and \
             tap Pair there."
        ),
        "{}",
        h.text
    );
}

#[test]
fn pairing_shows_the_guide_without_the_pair_button_or_the_phones() {
    // First run (open until an iPhone connects) and a pairing window: the guide only.
    for model in [
        pairing(None, false),
        pairing(None, true),
        pairing(Some(100), true),
        code(),
    ] {
        let mut h = Harness::new(model);
        h.frame(Vec::new());
        assert!(!has(&h, "Pair a new iPhone"));
        assert!(!has(&h, "Anna's iPhone"), "{:?}", h.labels());
    }
}

fn connecting(just_paired: bool) -> HomeModel {
    HomeModel {
        connection: Connection::Connecting {
            phone: Some("Anna's iPhone".into()),
            just_paired,
        },
        ..idle()
    }
}

#[test]
fn only_an_iphone_that_just_paired_is_walked_through_the_last_step() {
    // Paired in the window: the guide with its last step current, and "Paired".
    let mut h = Harness::new(connecting(true));
    h.frame(Vec::new());
    for line in [
        "Connecting to Anna's iPhone\n",
        "On Connect to CarPlay, tap Connect.\n",
        "Paired\n",
    ] {
        assert!(h.text.contains(line), "{line:?} in {}", h.text);
    }
    assert!(!has(&h, "Anna's iPhone"), "{:?}", h.labels());
    // An iPhone that paired before, reconnecting: it is not asked to connect again, so
    // no guide, and the paired iPhones as while waiting.
    let mut h = Harness::new(connecting(false));
    h.frame(Vec::new());
    assert!(
        h.text.contains(
            "Connecting to Anna's iPhone\nThe iPhone is setting up CarPlay over Wi-Fi. \
             CarPlay appears here when it\u{2019}s ready.\n"
        ),
        "{}",
        h.text
    );
    for absent in [
        "Connect to CarPlay",
        "Paired\n",
        "Available Cars",
        "Check the code",
    ] {
        assert!(!h.text.contains(absent), "{absent:?} in {}", h.text);
    }
    assert!(has(&h, "Anna's iPhone"), "{:?}", h.labels());
    assert!(!has(&h, "Pair a new iPhone"), "{:?}", h.labels());
}

#[test]
fn the_first_arrow_focuses_something_on_every_page() {
    // Pages without a main control focus their first one.
    for model in [pairing(None, false), code()] {
        let mut h = Harness::new(model);
        h.key(Key::ArrowDown);
        assert_eq!(h.focused().as_deref(), Some("Settings"));
    }
    let mut h = Harness::new(HomeModel {
        findings: vec![finding("a", true, "x")],
        ..idle()
    });
    h.home.set_page(Page::Problems);
    h.frame(Vec::new());
    h.key(Key::ArrowDown);
    assert_eq!(h.focused().as_deref(), Some("Back"));
    // The name page: the keyboard's first key, not the key below it.
    let mut h = Harness::new(idle());
    h.home.set_page(Page::Edit(TextField::Name));
    h.frame(Vec::new());
    h.key(Key::ArrowDown);
    assert_eq!(h.focused().as_deref(), Some("q"));
    // After moving to another page with keys, its main control has focus at once.
    let mut h = Harness::new(idle());
    h.key(Key::ArrowDown);
    h.key(Key::ArrowRight);
    assert_eq!(h.focused().as_deref(), Some("Anna's iPhone"));
    h.key(Key::Enter);
    h.frame(Vec::new());
    assert_eq!(h.home.page(), &Page::Phone("AA:BB:CC:DD:EE:01".into()));
    assert_eq!(h.focused().as_deref(), Some("Forget this iPhone"));
    h.key(Key::Escape);
    h.frame(Vec::new());
    assert_eq!(h.home.page(), &Page::Home);
    assert_eq!(h.focused().as_deref(), Some("Pair a new iPhone"));
}

#[test]
fn a_control_drawn_after_a_page_change_leaves_the_focus_to_the_next_page() {
    // Settings is drawn before the main page's main control, which must not take the focus
    // meant for the Settings page in the frame that opens it.
    let mut h = Harness::new(idle());
    h.key(Key::ArrowDown);
    for arrow in [Key::ArrowRight, Key::ArrowUp, Key::ArrowRight, Key::ArrowUp] {
        if h.focused().as_deref() == Some("Settings") {
            break;
        }
        h.key(arrow);
    }
    assert_eq!(h.focused().as_deref(), Some("Settings"));
    h.key(Key::Enter);
    assert_eq!(h.home.page(), &Page::Settings);
    assert_eq!(h.focused().as_deref(), Some("Name"));
    // Done on the name page (drawn before its keyboard) gives the focus back to Settings.
    h.key(Key::Enter);
    assert_eq!(h.home.page(), &Page::Edit(TextField::Name));
    h.key(Key::Escape);
    assert_eq!(h.home.page(), &Page::Settings);
    assert_eq!(h.focused().as_deref(), Some("Name"));
}

/// Every control on a page can be focused with the arrow keys alone, starting from the
/// first arrow press. Explores breadth-first, replaying each path on a fresh screen.
fn assert_arrows_reach_everything(model: &HomeModel, page: &Page, size: Vec2) {
    let start = |path: &[Key]| {
        let mut h = Harness::new(model.clone());
        h.size = size;
        h.home.set_page(page.clone());
        h.frame(Vec::new());
        for key in path {
            h.key(*key);
        }
        h
    };
    let all: BTreeSet<String> = start(&[])
        .home
        .targets()
        .iter()
        .filter(|t| t.enabled)
        .map(|t| t.label.clone())
        .collect();
    let mut seen = BTreeSet::new();
    let mut queue = VecDeque::from([vec![Key::ArrowDown]]);
    while let Some(path) = queue.pop_front() {
        let h = start(&path);
        let Some(label) = h.focused() else { continue };
        if !seen.insert(label) {
            continue;
        }
        for key in [
            Key::ArrowUp,
            Key::ArrowDown,
            Key::ArrowLeft,
            Key::ArrowRight,
        ] {
            let mut next = path.clone();
            next.push(key);
            queue.push_back(next);
        }
    }
    let missing: Vec<_> = all.difference(&seen).collect();
    assert!(
        missing.is_empty(),
        "{page:?} at {size:?}: arrows never reach {missing:?}"
    );
}

/// The banner a receiver on the host's own network shows (the receiver's words).
fn network_fallback() -> Finding {
    Finding {
        id: "network-fallback".into(),
        title: Text::message("finding.network-fallback.title"),
        detail: Text::message("finding.network-fallback.detail"),
        fixable: false,
        technical: "wlan0 is on 6 GHz.".into(),
    }
}

/// First pairing with that banner above the guide: the guide does not fit 480 points.
fn pairing_on_the_host_network() -> HomeModel {
    HomeModel {
        findings: vec![network_fallback()],
        ..pairing(None, false)
    }
}

impl Harness {
    fn key_with(&mut self, key: Key, modifiers: Modifiers) {
        let press = |pressed| Event::Key {
            key,
            physical_key: None,
            pressed,
            repeat: false,
            modifiers,
        };
        self.frame(vec![press(true), press(false)]);
        self.frame(Vec::new());
    }

    /// The scroll area with this id salt as the last frame left it.
    fn scrolled(&self, salt: &str) -> Scrolled {
        self.home.scrolls.get(salt).copied().unwrap_or_default()
    }
}

/// The last line of the pairing guide.
const GUIDE_END: &str = "Give it a few seconds with that screen open";
/// The last line of the card beside (or under) the guide.
const CARD_END: &str = "until one connects.";

#[test]
fn a_knob_scrolls_a_guide_with_no_controls_then_moves_on() {
    for size in SIZES {
        let mut h = Harness::new(pairing_on_the_host_network());
        h.size = size;
        h.frame(Vec::new());
        h.frame(Vec::new());
        // The guide's area and its last line: the left column, or on a narrow screen the
        // whole page, which ends with the card under the guide.
        let (salt, end) = if h.scrolled("home-main").max > 0.0 {
            ("home-main", GUIDE_END)
        } else {
            ("home", CARD_END)
        };
        let area = format!("Scroll {salt}");
        if h.scrolled(salt).max == 0.0 {
            // It fits: nothing to scroll, and no extra stop for the knob.
            assert!(h.shown.contains(end), "{size:?}: {}", h.shown);
            assert!(
                !h.labels().iter().any(|l| l.starts_with("Scroll")),
                "{size:?}"
            );
            continue;
        }
        assert!(
            !h.shown.contains(end),
            "{size:?}: the end starts out of view; {:?}; {}",
            h.scrolled(salt),
            h.shown
        );
        // Down reaches the guide (after the banner).
        for _ in 0..4 {
            if h.focused().as_deref() == Some(area.as_str()) {
                break;
            }
            h.key(Key::ArrowDown);
        }
        assert_eq!(h.focused().as_deref(), Some(area.as_str()), "{size:?}");
        assert_eq!(h.scrolled(salt).offset, 0.0, "{size:?}");
        // Each turn (Tab or Down, as knobs send either) scrolls, keeping the focus, until the
        // end shows.
        let mut turns = 0;
        while h.scrolled(salt).offset < h.scrolled(salt).max {
            let before = h.scrolled(salt).offset;
            h.key(if turns % 2 == 0 {
                Key::Tab
            } else {
                Key::ArrowDown
            });
            turns += 1;
            assert!(
                h.scrolled(salt).offset > before,
                "{size:?}: turn {turns} did not scroll"
            );
            assert_eq!(h.focused().as_deref(), Some(area.as_str()), "{size:?}");
            assert!(turns < 10, "{size:?}");
        }
        assert!(h.shown.contains(end), "{size:?}: {}", h.shown);
        // Past the end the next turn moves on, and the turn back returns to the guide.
        h.key(Key::Tab);
        assert_ne!(h.focused().as_deref(), Some(area.as_str()), "{size:?}");
        assert_eq!(h.scrolled(salt).offset, h.scrolled(salt).max, "{size:?}");
        h.key_with(Key::Tab, Modifiers::SHIFT);
        assert_eq!(h.focused().as_deref(), Some(area.as_str()), "{size:?}");
        // Back up (Shift+Tab or Up): it scrolls to the top first, then Up leaves it for the
        // banner.
        for turn in 0..10 {
            if h.scrolled(salt).offset == 0.0 {
                break;
            }
            if turn % 2 == 0 {
                h.key_with(Key::Tab, Modifiers::SHIFT);
            } else {
                h.key(Key::ArrowUp);
            }
            assert_eq!(h.focused().as_deref(), Some(area.as_str()), "{size:?}");
        }
        assert_eq!(h.scrolled(salt).offset, 0.0, "{size:?}");
        h.key(Key::ArrowUp);
        assert_eq!(
            h.focused().as_deref(),
            Some("CarPlay uses this computer\u{2019}s network"),
            "{size:?}"
        );
    }
}

#[test]
fn the_wheel_still_scrolls_the_guide_and_a_fitting_area_is_no_stop() {
    let mut h = Harness::new(pairing_on_the_host_network());
    h.frame(Vec::new());
    assert!(h.scrolled("home-main").max > 0.0);
    let pos = h.target("Scroll home-main").center();
    h.frame(vec![
        Event::PointerMoved(pos),
        Event::MouseWheel {
            unit: egui::MouseWheelUnit::Point,
            delta: vec2(0.0, -400.0),
            modifiers: Modifiers::NONE,
            phase: TouchPhase::Move,
            source: egui::MouseWheelSource::Wheel,
        },
    ]);
    for _ in 0..20 {
        h.frame(Vec::new());
    }
    assert_eq!(h.scrolled("home-main").offset, h.scrolled("home-main").max);
    assert!(h.shown.contains(GUIDE_END), "{}", h.shown);
    // Without the banner the guide fits: the knob goes from control to control.
    let mut h = Harness::new(pairing(None, false));
    h.frame(Vec::new());
    assert_eq!(h.scrolled("home-main").max, 0.0);
    assert!(!h.labels().iter().any(|l| l.starts_with("Scroll")));
}

#[test]
fn arrow_keys_reach_every_control() {
    let mut problems = idle();
    problems.findings = vec![finding("x", true, "Technical."), finding("y", false, "")];
    problems
        .phones
        .push(phone("Ben's iPhone", "AA:BB:CC:DD:EE:02", false));
    let quit = HomeModel {
        can_quit: true,
        ..idle()
    };
    // Fix in the banner with no other control near it (a first start that needs setup, or
    // pairing with a problem).
    let needs_setup = HomeModel {
        connection: Connection::Starting(Text::message("status.cannot-start-yet")),
        phones: Vec::new(),
        findings: vec![finding("needs-setup", true, "CAP_NET_ADMIN")],
        ..HomeModel::default()
    };
    let pairing_with_fix = HomeModel {
        findings: vec![finding("needs-setup", true, "")],
        ..pairing(Some(100), false)
    };
    let cases = [
        (problems.clone(), Page::Home),
        (needs_setup, Page::Home),
        (pairing_with_fix, Page::Home),
        (problems, Page::Problems),
        (running(false), Page::Home),
        (running(true), Page::Home),
        (pairing(None, true), Page::Home),
        (pairing_on_the_host_network(), Page::Home),
        (code(), Page::Home),
        (quit, Page::Settings),
        (android(), Page::Settings),
        (idle(), Page::ScreenSize),
        (idle(), Page::Phone("AA:BB:CC:DD:EE:01".into())),
        (idle(), Page::Edit(TextField::Name)),
    ];
    for (model, page) in &cases {
        assert_arrows_reach_everything(model, page, vec2(800.0, 480.0));
    }
    // The wide layout of the main page too.
    assert_arrows_reach_everything(&cases[0].0, &Page::Home, vec2(1280.0, 480.0));
}

/// Screen sizes in points: 800 x 480, 1024 x 600, 1280 x 720 and 1920 x 1080 (all 480
/// points tall at their scale), 1920 x 720 and portrait.
const SIZES: [Vec2; 5] = [
    vec2(800.0, 480.0),
    vec2(819.2, 480.0),
    vec2(853.3, 480.0),
    vec2(1280.0, 480.0),
    vec2(480.0, 800.0),
];

/// Everything on the page the harness last drew that does not fit: with `safe_area`, a
/// control outside the screen less 5 % on each side (a TV's overscan) or less than 56
/// points tall; a button label that sticks out of its button, or had to be drawn smaller or
/// broken inside a word; text cut short on its one line; and text wider than its column or
/// broken where it should not be (inside a word, or against the Chinese and Japanese rules,
/// [`typeset`](crate::typeset)).
fn misfits(h: &Harness, safe_area: bool) -> Vec<String> {
    let language = h.model.language();
    let excused: Vec<String> = TOO_LONG
        .iter()
        .filter(|(code, _, size)| *code == language.code() && *size == h.size)
        .map(|(_, key, _)| crate::i18n::text(language, key, &[]))
        .collect();
    let excused = |text: &str| excused.iter().any(|e| *e == text.replace('\n', ""));
    let mut found = Vec::new();
    if safe_area {
        let screen = Rect::from_min_size(Pos2::ZERO, h.size);
        let safe = screen.shrink2(h.size * 0.05 - vec2(0.01, 0.01));
        for t in h.home.targets() {
            if !safe.contains_rect(t.rect) {
                found.push(format!(
                    "{:?} at {:?} is outside the safe area {safe:?}",
                    t.label, t.rect
                ));
            }
            if t.rect.height() < 56.0 {
                found.push(format!("{:?} is {} points tall", t.label, t.rect.height()));
            }
        }
    }
    // A key's label drawn at 18 points, the smallest text a driver needs, still fits.
    let squeezed = h.home.squeezed.iter();
    for squeezed in squeezed.filter(|s| (s.over > 0.5 || s.broken) && !excused(&s.label)) {
        let mut how = Vec::new();
        if squeezed.over > 0.5 {
            how.push(format!("sticks out by {:.0} points", squeezed.over));
        }
        if squeezed.broken {
            how.push("has a word broken".to_owned());
        }
        if squeezed.smaller {
            how.push("at 18 points".to_owned());
        }
        found.push(format!("the label {:?} {}", squeezed.label, how.join(", ")));
    }
    for line in h.cut.lines() {
        found.push(format!("{line:?} is cut short"));
    }
    for galley in h.galleys.iter().filter(|g| !excused(g.text())) {
        found.extend(crate::typeset::tests::faults(
            galley,
            galley.job.wrap.max_width,
        ));
    }
    found
}

/// Text too long for its place, to be made shorter, by language, message and screen size.
/// None now: the words for Shift and Delete, which did not fit the keyboard's keys in
/// portrait in six languages (English too), gave way to drawn symbols (2026-11-28).
const TOO_LONG: &[(&str, &str, Vec2)] = &[];

/// `model` with its screens in `language`.
fn in_language(model: &HomeModel, language: Language) -> HomeModel {
    let mut model = model.clone();
    model.settings.language = LanguageSetting::Chosen(language);
    model
}

/// Fails with every misfit in `found`, one per line.
fn assert_no_misfits(found: &[String]) {
    assert!(
        found.is_empty(),
        "{} misfits:\n{}",
        found.len(),
        found.join("\n")
    );
}

/// The main page's tallest states: a problem above the status and its buttons.
fn main_page_models() -> Vec<HomeModel> {
    let problem = Finding {
        id: "x".into(),
        title: Text::message("finding.needs-setup.title"),
        detail: Text::message("finding.needs-setup.detail"),
        fixable: true,
        technical: "CAP_NET_ADMIN".into(),
    };
    let with_problems = |model: HomeModel| HomeModel {
        findings: vec![problem.clone(), problem.clone()],
        ..model
    };
    vec![
        idle(),
        with_problems(idle()),
        with_problems(running(false)),
        with_problems(running(true)),
        pairing(Some(161), true),
        pairing_on_the_host_network(),
        code(),
        HomeModel {
            confirm_code_here: true,
            ..with_problems(code())
        },
        HomeModel {
            connection: Connection::Starting(Text::message("status.starting")),
            ..with_problems(idle())
        },
        stopped(),
        with_problems(connecting(true)),
        with_problems(connecting(false)),
    ]
}

/// The main page's states in `languages`, at every size: what does not fit.
fn main_page_misfits(languages: &[Language]) -> Vec<String> {
    let mut found = Vec::new();
    for &language in languages {
        for size in SIZES {
            for model in &main_page_models() {
                let mut h = Harness::new(in_language(model, language));
                h.size = size;
                h.frame(Vec::new());
                let what = format!("{} {:?} at {size:?}", language.code(), model.connection);
                found.extend(
                    misfits(&h, true)
                        .into_iter()
                        .map(|m| format!("{what}: {m}")),
                );
            }
        }
    }
    found
}

#[test]
fn main_page_layouts_fit_every_screen_in_english_and_chinese() {
    assert_no_misfits(&main_page_misfits(&[
        Language::English,
        Language::ChineseSimplified,
    ]));
}

#[test]
fn main_page_layouts_fit_every_screen_in_french_and_italian() {
    assert_no_misfits(&main_page_misfits(&[Language::French, Language::Italian]));
}

#[test]
fn main_page_layouts_fit_every_screen_in_japanese_and_portuguese() {
    assert_no_misfits(&main_page_misfits(&[
        Language::Japanese,
        Language::PortugueseBrazil,
    ]));
}

#[test]
fn main_page_layouts_fit_every_screen_in_russian_and_spanish() {
    assert_no_misfits(&main_page_misfits(&[Language::Russian, Language::Spanish]));
}

/// The receiver stopped on a failure nothing here can fix.
fn stopped() -> HomeModel {
    HomeModel {
        connection: Connection::Stopped,
        findings: vec![Finding {
            id: "cannot-start".into(),
            title: Text::message("finding.cannot-start.state.title"),
            detail: Text::message("finding.cannot-start.state.detail"),
            fixable: false,
            technical: "creating /home/anna/.local/state/carplay: Permission denied.".into(),
        }],
        can_quit: true,
        ..HomeModel::default()
    }
}

#[test]
fn stopped_offers_quit_and_nothing_that_cannot_happen() {
    let mut running = Harness::new(idle());
    running.frame(Vec::new());
    assert!(running.labels().iter().any(|l| l == "Settings"));
    let mut h = Harness::new(stopped());
    h.frame(Vec::new());
    let labels = h.labels();
    assert!(!labels.iter().any(|l| l == "Settings"), "{labels:?}");
    assert!(!labels.iter().any(|l| l == "Fix"), "{labels:?}");
    assert_eq!(h.click("Quit"), [HomeAction::Quit]);
}

#[test]
fn stopping_closes_the_pages_whose_actions_nothing_takes() {
    // Opened while starting; then the receiver stops, and only Quit is left.
    for page in [
        Page::Settings,
        Page::Edit(TextField::Name),
        Page::ScreenSize,
        Page::Phone("AA:BB:CC:DD:EE:01".into()),
    ] {
        let mut h = Harness::new(HomeModel {
            connection: Connection::Starting(Text::message("status.starting")),
            ..idle()
        });
        h.home.set_page(page.clone());
        h.frame(Vec::new());
        assert_eq!(h.home.page(), &page);
        h.model = HomeModel {
            phones: idle().phones,
            ..stopped()
        };
        h.frame(Vec::new());
        assert_eq!(h.home.page(), &Page::Home, "{page:?}");
    }
    // The problem that stopped it stays readable.
    let mut h = Harness::new(stopped());
    h.home.set_page(Page::Problems);
    h.frame(Vec::new());
    assert_eq!(h.home.page(), &Page::Problems);
}

/// The other pages in `languages`, at every size: what does not fit, and what scrolls.
/// Android's Settings has one row more (its own page) and scrolls 480 points tall: the keys
/// bring its last rows into view (`the_note_about_saving_is_never_cut_short`,
/// `restart_is_offered_on_every_device_directly_above_quit`).
fn other_page_misfits(languages: &[Language]) -> Vec<String> {
    let quit = HomeModel {
        can_quit: true,
        ..running(false)
    };
    let changed = |h: &mut Harness| {
        h.home.draft = Some(Draft {
            from: h.model.settings.clone(),
            edited: Settings {
                name: "Van".into(),
                ..h.model.settings.clone()
            },
        });
    };
    let confirm = |h: &mut Harness| h.home.confirm_forget = true;
    let physical = |h: &mut Harness| h.home.set_physical_keyboard(true);
    let nothing = |_: &mut Harness| {};
    let phone = Page::Phone("AA:BB:CC:DD:EE:01".into());
    // Each page, and whether it fits without scrolling.
    let cases: [(HomeModel, Page, Setup<'_>, bool); 8] = [
        (quit.clone(), Page::Settings, &nothing, true),
        // The note that saving restarts Wi-Fi and Bluetooth, beside the title or under the
        // bar, which can push the last row out of view (the keys bring it back).
        (quit, Page::Settings, &changed, false),
        (idle(), Page::ScreenSize, &nothing, true),
        (idle(), Page::Language, &nothing, true),
        (running(false), phone.clone(), &nothing, true),
        // Forget and Cancel.
        (running(false), phone, &confirm, true),
        (idle(), Page::Edit(TextField::Name), &nothing, true),
        (idle(), Page::Edit(TextField::Name), &physical, true),
    ];
    let mut found = Vec::new();
    for &language in languages {
        for size in SIZES {
            for (model, page, setup, fits) in &cases {
                let mut h = Harness::new(in_language(model, language));
                h.size = size;
                h.home.set_page(page.clone());
                setup(&mut h);
                h.frame(Vec::new());
                h.frame(Vec::new());
                let what = format!("{} {page:?} at {size:?}", language.code());
                found.extend(
                    misfits(&h, *fits)
                        .into_iter()
                        .map(|m| format!("{what}: {m}")),
                );
                for (salt, scrolled) in &h.home.scrolls {
                    if *fits && scrolled.max > 0.5 {
                        found.push(format!("{what}: {salt} scrolls {:.0} points", scrolled.max));
                    }
                }
            }
        }
    }
    found
}

#[test]
fn other_pages_fit_without_scrolling_in_english_chinese_french_and_italian() {
    assert_no_misfits(&other_page_misfits(&[
        Language::English,
        Language::ChineseSimplified,
        Language::French,
        Language::Italian,
    ]));
}

#[test]
fn other_pages_fit_without_scrolling_in_japanese_portuguese_russian_and_spanish() {
    assert_no_misfits(&other_page_misfits(&[
        Language::Japanese,
        Language::PortugueseBrazil,
        Language::Russian,
        Language::Spanish,
    ]));
}

/// The problems page scrolls when it has to; what is on it fits, in every language and at
/// every size: Fix and Details, the open details.
#[test]
fn the_problems_page_fits_every_screen_in_every_language() {
    let problems = HomeModel {
        findings: vec![
            Finding {
                id: "needs-setup".into(),
                title: Text::message("finding.needs-setup.title"),
                detail: Text::message("finding.needs-setup.detail"),
                fixable: true,
                technical: "CAP_NET_ADMIN".into(),
            },
            Finding {
                id: "btmgmt".into(),
                title: Text::message("finding.btmgmt.title"),
                detail: Text::message("finding.btmgmt.detail"),
                fixable: false,
                technical: "sudo apt install bluez".into(),
            },
        ],
        ..idle()
    };
    let mut found = Vec::new();
    for language in Language::ALL {
        for size in SIZES {
            for open in [false, true] {
                let mut h = Harness::new(in_language(&problems, language));
                h.size = size;
                h.home.set_page(Page::Problems);
                if open {
                    h.home.open_details("needs-setup");
                }
                h.frame(Vec::new());
                h.frame(Vec::new());
                let what = format!("{} problems (details {open}) at {size:?}", language.code());
                found.extend(
                    misfits(&h, false)
                        .into_iter()
                        .map(|m| format!("{what}: {m}")),
                );
            }
        }
    }
    assert_no_misfits(&found);
}

#[test]
fn nothing_a_driver_needs_is_smaller_than_18_points() {
    // Only the fine print, for whoever fixes things by hand, is smaller: technical details
    // and the Bluetooth address.
    let technical = "error: no such device wlan9";
    let problems = HomeModel {
        findings: vec![finding("a", true, technical), finding("b", false, "")],
        can_quit: true,
        ..running(false)
    };
    let changed = |h: &mut Harness| {
        h.home.draft = Some(Draft {
            from: h.model.settings.clone(),
            edited: Settings {
                name: "Van".into(),
                ..h.model.settings.clone()
            },
        });
    };
    let details = |h: &mut Harness| h.home.open_details("a");
    let nothing = |_: &mut Harness| {};
    let cases: [(HomeModel, Page, Setup<'_>); 7] = [
        // The banner's explanation.
        (problems.clone(), Page::Home, &nothing),
        // The steps' numbers.
        (pairing(Some(100), true), Page::Home, &nothing),
        // The rows' explanations, and the note beside the title or under the bar.
        (problems.clone(), Page::Settings, &nothing),
        (problems.clone(), Page::Settings, &changed),
        (
            problems.clone(),
            Page::Phone("AA:BB:CC:DD:EE:01".into()),
            &nothing,
        ),
        (problems.clone(), Page::Problems, &details),
        (idle(), Page::Edit(TextField::Name), &nothing),
    ];
    for size in [vec2(800.0, 480.0), vec2(1280.0, 480.0)] {
        for (model, page, setup) in &cases {
            let mut h = Harness::new(model.clone());
            h.size = size;
            h.home.set_page(page.clone());
            setup(&mut h);
            h.frame(Vec::new());
            h.frame(Vec::new());
            for line in h.small.lines() {
                assert!(
                    line == technical || line == "Bluetooth address AA:BB:CC:DD:EE:01",
                    "{line:?} is smaller than 18 points on {page:?} at {size:?}"
                );
            }
        }
    }
}

#[test]
fn the_note_about_saving_is_never_cut_short() {
    // At 800 x 480 the warning does not fit beside the title: it goes under the bar, whole.
    // With every row Android has (its own page, Restart, Quit), the rows then scroll, and the
    // last comes into view when the keys reach it.
    let note = "Saving restarts Wi-Fi and Bluetooth, so CarPlay disconnects.";
    for size in SIZES {
        let mut h = Harness::new(HomeModel {
            can_quit: true,
            ..android()
        });
        h.size = size;
        h.home.set_page(Page::Settings);
        h.home.draft = Some(Draft {
            from: Settings::default(),
            edited: Settings {
                name: "Van".into(),
                ..Settings::default()
            },
        });
        h.frame(Vec::new());
        h.frame(Vec::new());
        assert!(h.shown.contains(note), "{size:?}: {}", h.shown);
        assert!(!h.cut.contains("Saving"), "{size:?}: {}", h.cut);
        for _ in 0..8 {
            if h.focused().as_deref() == Some("Quit") {
                break;
            }
            h.key(Key::ArrowDown);
        }
        // `focused` compares last frame's rects: two more frames after a scroll.
        h.frame(Vec::new());
        h.frame(Vec::new());
        assert_eq!(h.focused().as_deref(), Some("Quit"), "{size:?}");
        let safe =
            Rect::from_min_size(Pos2::ZERO, h.size).shrink2(h.size * 0.05 - vec2(0.01, 0.01));
        assert!(safe.contains_rect(h.target("Quit")), "{size:?}");
    }
}

#[test]
fn durations_and_screen_names_read_as_words() {
    for (secs, wanted) in [
        (180, "only for 3 minutes after"),
        (60, "only for 1 minute after"),
        (90, "only for 90 seconds after"),
        (1, "only for 1 second after"),
    ] {
        let h = Harness::new(HomeModel {
            pairing_window_secs: secs,
            ..idle()
        });
        assert!(h.text.contains(wanted), "{secs}: {}", h.text);
    }
    assert_eq!(clock(161), "2:41");
    assert_eq!(spaced_code("482913"), "482 913");
    for size in SCREEN_SIZES {
        assert_ne!(screen_name(size), "settings.screen.custom", "{size:?}");
    }
}
