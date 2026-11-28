//! The receiver's home screen ([`carplay_ui::HomeUi`], the same screens as the Linux receiver)
//! inside the app's `GLSurfaceView`.
//!
//! The app describes what to show as JSON ([`ModelJson`], built from its receiver status,
//! settings and permissions) and passes touches and keys in Android's terms; each frame runs
//! egui here and comes back as JSON ([`FrameJson`]): what the user asked for
//! ([`ActionJson`]), when to draw again, and whether Back belongs to the screen. On Android the
//! frame is painted with OpenGL ES ([`carplay_media::android_gl`]) on the view's GL thread.
//!
//! Input and the model arrive on the main thread and frames run on the GL thread, so the
//! screen's state lives behind one lock ([`HOST`]); the painter belongs to the GL thread.

use std::sync::{Mutex, PoisonError};
use std::time::{Duration, Instant};

use carplay_ui::egui::{
    self, ClippedPrimitive, Color32, Event as EguiEvent, Key as EguiKey, Modifiers, Pos2, RawInput,
    TexturesDelta, ViewportId, vec2,
};
use carplay_ui::{
    Connection, Device, Finding, HomeAction, HomeModel, HomeUi, Language, LanguageSetting, Message,
    Page, PairedPhone, ScreenSize, Settings, SystemFonts, Text,
};
use serde::{Deserialize, Serialize};

/// Repaint delays egui asks for beyond this mean "no repaint needed".
const NEVER: Duration = Duration::from_secs(3600);

/// The home screen, shared by the main thread (input, model) and the GL thread (frames).
pub static HOST: Mutex<Option<Host>> = Mutex::new(None);

/// Runs `f` on the home screen, creating it on first use.
pub fn with_host<T>(f: impl FnOnce(&mut Host) -> T) -> T {
    let mut host = HOST.lock().unwrap_or_else(PoisonError::into_inner);
    f(host.get_or_insert_with(Host::new))
}

/// What the app shows, as it sends it: [`HomeModel`] in JSON.
#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
#[allow(clippy::struct_excessive_bools)] // As `HomeModel`, field for field.
pub struct ModelJson {
    receiver_name: String,
    connection: ConnectionJson,
    #[serde(default)]
    phones: Vec<PhoneJson>,
    settings: SettingsJson,
    #[serde(default)]
    findings: Vec<FindingJson>,
    bluetooth: bool,
    dark: bool,
    can_quit: bool,
    pairing_window_secs: u32,
    /// The platform page's label (`settings.platform.device-report`).
    #[serde(default)]
    platform_settings: Option<TextJson>,
    /// The kind of device, under its old name.
    device_noun: DeviceJson,
    #[serde(default)]
    pairing_name: Option<String>,
    /// Android's own dialog asks to confirm the pairing code here too.
    #[serde(default)]
    confirm_code_here: bool,
    /// The locale Automatic stands for, as a BCP 47 tag (`fr-FR`, `zh-Hans-CN`): the app's
    /// own if one is set, else the system's. Absent: English.
    #[serde(default)]
    system_locale: Option<String>,
}

/// Words for the screen ([`Text`]) as HomeModel.kt writes them: a catalog message and the
/// values of its placeholders, `{"key": "status.starting"}` or `{"key":
/// "android.finding.pair-again.title", "args": {"phone": "Anna"}}` (values as
/// [`crate::language::arg`] reads them), or a string: a key, or words shown as they are
/// ([`Text::key_or_plain`]).
#[derive(Debug, Clone, Deserialize)]
#[serde(untagged)]
enum TextJson {
    Plain(String),
    Message(MessageJson),
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
struct MessageJson {
    key: String,
    #[serde(default)]
    args: serde_json::Map<String, serde_json::Value>,
}

impl From<TextJson> for Text {
    fn from(text: TextJson) -> Self {
        match text {
            TextJson::Plain(text) => Self::key_or_plain(text),
            TextJson::Message(MessageJson { key, args }) => {
                let mut message = Message::new(key);
                for (name, value) in args {
                    if let Some(arg) = crate::language::arg(&value) {
                        message = message.with(name, arg);
                    }
                }
                Self::Message(message)
            }
        }
    }
}

/// [`Device`], as HomeModel.kt names it.
#[derive(Debug, Clone, Copy, Deserialize)]
enum DeviceJson {
    #[serde(rename = "car")]
    Car,
    #[serde(rename = "TV")]
    Tv,
}

/// [`Connection`], tagged by `state`.
#[derive(Debug, Clone, Deserialize)]
#[serde(
    tag = "state",
    rename_all = "camelCase",
    rename_all_fields = "camelCase",
    deny_unknown_fields
)]
enum ConnectionJson {
    Starting {
        text: TextJson,
    },
    Idle,
    Pairing {
        #[serde(default)]
        seconds_left: Option<u32>,
    },
    PairingCode {
        code: String,
    },
    Connecting {
        #[serde(default)]
        phone: Option<String>,
        /// The phone paired just now (else a known one is reconnecting).
        #[serde(default)]
        just_paired: bool,
    },
    CarPlay {
        phone: String,
        in_front: bool,
    },
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct PhoneJson {
    name: String,
    address: String,
    connected: bool,
    carplay_key: bool,
}

/// The settings the screen offers on Android: the name and the CarPlay picture size. The
/// Wi-Fi network is chosen by the app.
#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct SettingsJson {
    name: String,
    #[serde(default)]
    screen: Option<SizeJson>,
    screen_automatic: bool,
    /// The Language setting as `saveSettings` gives it ([`LanguageSetting::code`]):
    /// `"automatic"` or a language's code. Absent: Automatic.
    #[serde(default)]
    language: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SizeJson {
    width: u16,
    height: u16,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct FindingJson {
    id: String,
    title: TextJson,
    detail: TextJson,
    fixable: bool,
    #[serde(default)]
    technical: String,
}

impl From<ModelJson> for HomeModel {
    fn from(m: ModelJson) -> Self {
        Self {
            receiver_name: m.receiver_name,
            connection: match m.connection {
                ConnectionJson::Starting { text } => Connection::Starting(text.into()),
                ConnectionJson::Idle => Connection::Idle,
                ConnectionJson::Pairing { seconds_left } => Connection::Pairing { seconds_left },
                ConnectionJson::PairingCode { code } => Connection::PairingCode { code },
                ConnectionJson::Connecting { phone, just_paired } => {
                    Connection::Connecting { phone, just_paired }
                }
                ConnectionJson::CarPlay { phone, in_front } => {
                    Connection::CarPlay { phone, in_front }
                }
            },
            phones: m
                .phones
                .into_iter()
                .map(|p| PairedPhone {
                    name: p.name,
                    address: p.address,
                    connected: p.connected,
                    carplay_key: p.carplay_key,
                })
                .collect(),
            settings: Settings {
                name: m.settings.name,
                screen: m.settings.screen.map(|s| ScreenSize {
                    width: s.width,
                    height: s.height,
                }),
                screen_automatic: m.settings.screen_automatic,
                // Settings.kt keeps the `language` of the last saveSettings action.
                language: m
                    .settings
                    .language
                    .as_deref()
                    .and_then(LanguageSetting::from_code)
                    .unwrap_or_default(),
            },
            findings: m
                .findings
                .into_iter()
                .map(|f| Finding {
                    id: f.id,
                    title: f.title.into(),
                    detail: f.detail.into(),
                    fixable: f.fixable,
                    technical: f.technical,
                })
                .collect(),
            bluetooth: m.bluetooth,
            dark: m.dark,
            can_quit: m.can_quit,
            pairing_window_secs: m.pairing_window_secs,
            platform_settings: m.platform_settings.map(Text::from),
            device: match m.device_noun {
                DeviceJson::Car => Device::Car,
                DeviceJson::Tv => Device::Tv,
            },
            pairing_name: m.pairing_name,
            confirm_code_here: m.confirm_code_here,
            // AppLanguage.kt: the app's own locale (LocaleManager) if one is set, else the
            // system's; the model comes again when Android's configuration changes. The
            // same two values resolve the language of the app's own words
            // (`crate::language`).
            system_language: m
                .system_locale
                .as_deref()
                .and_then(Language::from_locale)
                .unwrap_or_default(),
        }
    }
}

/// What the user asked for, as the app receives it ([`HomeAction`] in JSON).
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(
    tag = "type",
    rename_all = "camelCase",
    rename_all_fields = "camelCase"
)]
pub enum ActionJson {
    OpenPairing,
    ReturnToCarPlay,
    Disconnect,
    Forget {
        address: String,
    },
    SaveSettings {
        name: String,
        screen: Option<SizeJson>,
        screen_automatic: bool,
        /// [`LanguageSetting::code`]: `"automatic"` or a language's code.
        language: &'static str,
    },
    FixProblems,
    Restart,
    Quit,
    OpenPlatformSettings,
}

impl From<HomeAction> for ActionJson {
    fn from(action: HomeAction) -> Self {
        match action {
            HomeAction::OpenPairing => Self::OpenPairing,
            HomeAction::ReturnToCarPlay => Self::ReturnToCarPlay,
            HomeAction::Disconnect => Self::Disconnect,
            HomeAction::Forget(address) => Self::Forget { address },
            HomeAction::SaveSettings(s) => Self::SaveSettings {
                name: s.name,
                screen: s.screen.map(|s| SizeJson {
                    width: s.width,
                    height: s.height,
                }),
                screen_automatic: s.screen_automatic,
                // MainActivity.saveSettings keeps it in Settings.kt; a new language alone
                // shows at once and restarts nothing (`Settings.restarts`, as
                // `Settings::restarts`).
                language: s.language.code(),
            },
            HomeAction::FixProblems => Self::FixProblems,
            HomeAction::Restart => Self::Restart,
            HomeAction::Quit => Self::Quit,
            HomeAction::OpenPlatformSettings => Self::OpenPlatformSettings,
        }
    }
}

/// One frame's answer to the app.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct FrameJson {
    /// What the user asked for in this frame.
    pub actions: Vec<ActionJson>,
    /// Draw again after this many milliseconds without new input, if egui wants that.
    pub repaint_ms: Option<u64>,
    /// Back belongs to the screen (another page is open, or it goes back to CarPlay);
    /// otherwise Android handles it.
    pub back: bool,
}

/// A frame ready to paint.
#[derive(Debug)]
pub struct Frame {
    pub json: FrameJson,
    pub primitives: Vec<ClippedPrimitive>,
    pub textures: TexturesDelta,
    pub pixels_per_point: f32,
    pub size_px: [u32; 2],
    /// The colour to clear to first: the edge of the backdrop.
    pub clear: Color32,
}

impl Drop for Frame {
    /// Texture changes no painter took (no GL surface yet, or host tests) are dropped: the
    /// next surface starts a new egui context, which sends every texture again.
    fn drop(&mut self) {
        self.textures.clear();
    }
}

/// A touch as `MotionEvent` reports it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TouchAction {
    Down,
    Up,
    Move,
    Cancel,
}

impl TouchAction {
    /// From `MotionEvent.getActionMasked()` for the first pointer.
    pub fn from_android(action: i32) -> Option<Self> {
        match action {
            0 => Some(Self::Down),
            1 => Some(Self::Up),
            2 => Some(Self::Move),
            3 => Some(Self::Cancel),
            _ => None,
        }
    }
}

/// The home screen's egui state.
#[derive(Debug)]
pub struct Host {
    ctx: egui::Context,
    ui: HomeUi,
    model: HomeModel,
    /// Input gathered since the last frame.
    events: Vec<EguiEvent>,
    modifiers: Modifiers,
    /// A finger is down on the screen.
    touching: bool,
    start: Instant,
    size_px: [u32; 2],
    max_texture_side: Option<usize>,
}

impl Default for Host {
    fn default() -> Self {
        Self::new()
    }
}

impl Host {
    pub fn new() -> Self {
        let mut ui = HomeUi::new();
        // Names in scripts IBM Plex Sans lacks, in Android's fonts (kept for new surfaces).
        ui.set_system_fonts(SystemFonts::android());
        Self {
            ctx: egui::Context::default(),
            ui,
            model: HomeModel::default(),
            events: Vec::new(),
            modifiers: Modifiers::NONE,
            touching: false,
            start: Instant::now(),
            size_px: [0, 0],
            max_texture_side: None,
        }
    }

    /// A new GL context: egui starts over so it sends every texture again. The page stays.
    pub fn new_surface(&mut self, max_texture_side: Option<usize>) {
        self.ctx = egui::Context::default();
        self.max_texture_side = max_texture_side;
        self.touching = false;
    }

    /// The surface's size in pixels.
    pub fn resize(&mut self, width: u32, height: u32) {
        self.size_px = [width, height];
    }

    /// Replaces the model (JSON from the app). Returns whether it changed.
    pub fn set_model_json(&mut self, json: &str) -> Result<bool, serde_json::Error> {
        let model: HomeModel = serde_json::from_str::<ModelJson>(json)?.into();
        if model == self.model {
            return Ok(false);
        }
        self.model = model;
        Ok(true)
    }

    pub fn model(&self) -> &HomeModel {
        &self.model
    }

    pub fn ui(&self) -> &HomeUi {
        &self.ui
    }

    /// CarPlay took the screen: back to the main page, unsaved edits dropped.
    pub fn reset(&mut self) {
        self.ui.reset();
        self.touching = false;
        // Input not drawn yet was meant for the page just left, not for the main page drawn
        // next; key releases still count, so no key stays held.
        self.events
            .retain(|event| matches!(event, EguiEvent::Key { pressed: false, .. }));
        self.events.push(EguiEvent::PointerGone);
    }

    /// Whether a physical keyboard is attached (text fields then take typing directly).
    pub fn set_physical_keyboard(&mut self, present: bool) {
        self.ui.set_physical_keyboard(present);
    }

    fn pixels_per_point(&self) -> f32 {
        carplay_ui::pixels_per_point(self.size_px[0], self.size_px[1])
    }

    /// The first finger (the app passes no others), in surface pixels.
    pub fn touch(&mut self, action: TouchAction, x: f32, y: f32) {
        let ppp = self.pixels_per_point();
        let pos = Pos2::new(x / ppp, y / ppp);
        match action {
            TouchAction::Down => {
                self.touching = true;
                self.events.push(EguiEvent::PointerMoved(pos));
                self.events.push(EguiEvent::PointerButton {
                    pos,
                    button: egui::PointerButton::Primary,
                    pressed: true,
                    modifiers: self.modifiers,
                });
            }
            TouchAction::Move if self.touching => {
                self.events.push(EguiEvent::PointerMoved(pos));
            }
            TouchAction::Move => {}
            TouchAction::Up | TouchAction::Cancel => {
                if self.touching {
                    self.touching = false;
                    // A cancelled touch ends away from every control, so nothing is clicked.
                    let pos = if action == TouchAction::Cancel {
                        Pos2::new(-1.0, -1.0)
                    } else {
                        pos
                    };
                    self.events.push(EguiEvent::PointerMoved(pos));
                    self.events.push(EguiEvent::PointerButton {
                        pos,
                        button: egui::PointerButton::Primary,
                        pressed: false,
                        modifiers: self.modifiers,
                    });
                }
                // A finger leaves no hover behind.
                self.events.push(EguiEvent::PointerGone);
            }
        }
    }

    /// A key from `KeyEvent`: its key code, whether it went down, whether it repeats, its
    /// character (`getUnicodeChar()`, 0 for none) and whether Shift is held. Returns whether
    /// the screen uses it.
    pub fn key(&mut self, code: i32, down: bool, repeat: bool, unicode: u32, shift: bool) -> bool {
        self.modifiers = Modifiers {
            shift,
            ..Modifiers::NONE
        };
        let key = android_key(code);
        if let Some(key) = key {
            self.events.push(EguiEvent::Key {
                key,
                physical_key: None,
                pressed: down,
                repeat,
                modifiers: self.modifiers,
            });
        }
        let text = char::from_u32(unicode).filter(|c| !c.is_control());
        if down && let Some(c) = text {
            self.events.push(EguiEvent::Text(c.to_string()));
        }
        // The keys that move and press (arrows, Enter, Space, Back, ...) are the screen's.
        // Those that only type (digits, letters, punctuation) are its own while a text
        // setting is open; elsewhere they just tell it a keyboard is there, and Android keeps
        // them (a remote's digits).
        let navigates = key.is_some() && !matches!(code, 7..=16 | 29..=54);
        let editing = matches!(self.ui.page(), Page::Edit(_));
        navigates || (editing && (key.is_some() || text.is_some()))
    }

    /// Runs one egui frame for the current model.
    pub fn frame(&mut self) -> Frame {
        let ppp = self.pixels_per_point();
        #[allow(clippy::cast_precision_loss)] // Screen sizes are far below 2^24.
        let screen = egui::Rect::from_min_size(
            Pos2::ZERO,
            vec2(self.size_px[0] as f32 / ppp, self.size_px[1] as f32 / ppp),
        );
        let mut raw = RawInput {
            screen_rect: Some(screen),
            time: Some(self.start.elapsed().as_secs_f64()),
            events: std::mem::take(&mut self.events),
            max_texture_side: self.max_texture_side,
            ..RawInput::default()
        };
        raw.viewports
            .entry(ViewportId::ROOT)
            .or_default()
            .native_pixels_per_point = Some(ppp);
        let (ui, model) = (&mut self.ui, &self.model);
        let mut actions = Vec::new();
        let mut output = self.ctx.run_pass(raw, |ctx| actions = ui.show(ctx, model));
        let repaint_ms = output
            .viewport_output
            .get(&ViewportId::ROOT)
            .map(|v| v.repaint_delay)
            .filter(|delay| *delay < NEVER)
            .map(|delay| u64::try_from(delay.as_millis()).unwrap_or(u64::MAX));
        let textures = std::mem::take(&mut output.textures_delta);
        let primitives = self
            .ctx
            .tessellate(std::mem::take(&mut output.shapes), output.pixels_per_point);
        let back = *self.ui.page() != Page::Home
            || matches!(
                self.model.connection,
                Connection::CarPlay {
                    in_front: false,
                    ..
                }
            );
        Frame {
            json: FrameJson {
                actions: actions.into_iter().map(ActionJson::from).collect(),
                repaint_ms,
                back,
            },
            primitives,
            textures,
            pixels_per_point: output.pixels_per_point,
            size_px: self.size_px,
            clear: self.ctx.global_style().visuals.panel_fill,
        }
    }
}

/// egui's key for an Android key code (`KeyEvent.KEYCODE_*`). Back is Escape: up one page.
fn android_key(code: i32) -> Option<EguiKey> {
    Some(match code {
        4 | 111 => EguiKey::Escape,
        19 => EguiKey::ArrowUp,
        20 => EguiKey::ArrowDown,
        21 => EguiKey::ArrowLeft,
        22 => EguiKey::ArrowRight,
        23 | 66 | 160 => EguiKey::Enter,
        61 => EguiKey::Tab,
        62 => EguiKey::Space,
        67 => EguiKey::Backspace,
        112 => EguiKey::Delete,
        92 => EguiKey::PageUp,
        93 => EguiKey::PageDown,
        122 => EguiKey::Home,
        123 => EguiKey::End,
        // KEYCODE_0 to KEYCODE_9 and KEYCODE_A to KEYCODE_Z: keys that type, which tell the
        // screen a physical keyboard is there.
        7..=16 => EguiKey::from_name(&char::from(b'0' + digit(code)?).to_string())?,
        29..=54 => EguiKey::from_name(&char::from(b'A' + letter(code)?).to_string())?,
        _ => return None,
    })
}

fn digit(code: i32) -> Option<u8> {
    u8::try_from(code - 7).ok()
}

fn letter(code: i32) -> Option<u8> {
    u8::try_from(code - 29).ok()
}

/// The painter, on the GL thread.
#[cfg(target_os = "android")]
// Clippy asks for the `const` initializer the thread-local already has.
#[allow(clippy::missing_const_for_thread_local)]
mod gl {
    use std::cell::RefCell;

    use carplay_media::android_gl::{GlError, GlPainter};

    use super::{Frame, with_host};

    thread_local! {
        static PAINTER: RefCell<Option<GlPainter>> = const { RefCell::new(None) };
    }

    /// `onSurfaceCreated`: a new GL context. The old painter's objects went with the old
    /// context, so it is dropped without deleting them, before the new one is made: if that
    /// fails, nothing paints with the old one's objects in the new context.
    pub fn surface_created() -> Result<(), GlError> {
        PAINTER.with_borrow_mut(|p| *p = None);
        let painter = GlPainter::new()?;
        let side = painter.max_texture_side();
        PAINTER.with_borrow_mut(|p| *p = Some(painter));
        with_host(|host| host.new_surface(Some(side)));
        Ok(())
    }

    pub fn paint(frame: &mut Frame) {
        PAINTER.with_borrow_mut(|painter| {
            if let Some(painter) = painter {
                painter.paint(
                    frame.size_px,
                    frame.pixels_per_point,
                    frame.clear,
                    &frame.primitives,
                    &mut frame.textures,
                );
            }
        });
    }
}

/// `onSurfaceCreated` on the GL thread. Returns why the painter could not be made.
pub fn surface_created() -> Result<(), String> {
    #[cfg(target_os = "android")]
    {
        gl::surface_created().map_err(|err| err.to_string())
    }
    #[cfg(not(target_os = "android"))]
    {
        with_host(|host| host.new_surface(None));
        Ok(())
    }
}

/// `onDrawFrame` on the GL thread: runs a frame, paints it, and returns its JSON.
pub fn draw() -> String {
    // The lock is held only while egui runs, not while painting.
    #[allow(unused_mut)] // Painted (mutably) on Android only.
    let mut frame = with_host(Host::frame);
    #[cfg(target_os = "android")]
    gl::paint(&mut frame);
    serde_json::to_string(&frame.json).unwrap_or_else(|_| "{}".to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    const MODEL: &str = r#"{
        "receiverName": "Android",
        "connection": {"state": "idle"},
        "phones": [{"name": "Anna's iPhone", "address": "AA:BB:CC:DD:EE:01", "connected": false, "carplayKey": true}],
        "settings": {"name": "Android", "screen": {"width": 1024, "height": 600}, "screenAutomatic": true},
        "findings": [],
        "bluetooth": true,
        "dark": true,
        "canQuit": false,
        "pairingWindowSecs": 180,
        "platformSettings": "Device report",
        "deviceNoun": "TV",
        "pairingName": "Pixel Tablet"
    }"#;

    fn host() -> Host {
        let mut host = Host::new();
        host.resize(1024, 600);
        assert!(host.set_model_json(MODEL).unwrap());
        host.frame();
        host
    }

    /// Runs `n` frames; returns the actions of all and the last frame.
    fn frames(host: &mut Host, n: usize) -> (Vec<ActionJson>, FrameJson) {
        let mut actions = Vec::new();
        let mut last = None;
        for _ in 0..n {
            let frame = host.frame().json.clone();
            actions.extend(frame.actions.iter().cloned());
            last = Some(frame);
        }
        (actions, last.expect("at least one frame"))
    }

    /// Taps the control with this label; returns the frame after (with every action since).
    fn tap(host: &mut Host, label: &str) -> FrameJson {
        let target = host
            .ui()
            .targets()
            .iter()
            .find(|t| t.label == label)
            .unwrap_or_else(|| panic!("no {label}"))
            .rect;
        let ppp = host.pixels_per_point();
        let (x, y) = (target.center().x * ppp, target.center().y * ppp);
        host.touch(TouchAction::Down, x, y);
        let (mut actions, _) = frames(host, 1);
        host.touch(TouchAction::Up, x, y);
        let (more, mut last) = frames(host, 2);
        actions.extend(more);
        last.actions = actions;
        last
    }

    #[test]
    fn the_language_arrives_as_the_system_locale_and_the_setting() {
        let mut host = host();
        assert_eq!(host.model().language(), Language::English, "none sent");
        let with = |locale: &str, setting: &str| {
            MODEL
                .replace(
                    r#""pairingName": "Pixel Tablet""#,
                    &format!(r#""pairingName": "Pixel Tablet", "systemLocale": "{locale}""#),
                )
                .replace(
                    r#""screenAutomatic": true}"#,
                    &format!(r#""screenAutomatic": true, "language": "{setting}"}}"#),
                )
        };
        assert!(
            host.set_model_json(&with("zh-Hans-CN", "automatic"))
                .unwrap()
        );
        assert_eq!(host.model().system_language, Language::ChineseSimplified);
        assert_eq!(host.model().language(), Language::ChineseSimplified);
        assert!(host.set_model_json(&with("ja-JP", "ru")).unwrap());
        assert_eq!(host.model().system_language, Language::Japanese);
        assert_eq!(host.model().language(), Language::Russian);
        assert!(host.set_model_json(&with("de-DE", "tlh")).unwrap());
        assert_eq!(host.model().language(), Language::English);
    }

    #[test]
    fn the_model_arrives_as_json() {
        let host = host();
        let model = host.model();
        assert_eq!(model.connection, Connection::Idle);
        assert_eq!(model.phones[0].name, "Anna's iPhone");
        assert!(model.phones[0].carplay_key);
        assert_eq!(
            model.settings.screen,
            Some(ScreenSize {
                width: 1024,
                height: 600
            })
        );
        assert_eq!(
            model.platform_settings,
            Some(Text::plain("Device report")),
            "words that name no message are shown as they are"
        );
        assert_eq!(model.device, Device::Tv);
        assert_eq!(model.pairing_name(), "Pixel Tablet");
        for (json, expected) in [
            (
                r#"{"state":"starting","text":"Starting"}"#,
                Connection::Starting(Text::plain("Starting")),
            ),
            (
                r#"{"state":"starting","text":"status.restarting-wifi"}"#,
                Connection::Starting(Text::message("status.restarting-wifi")),
            ),
            (
                r#"{"state":"pairing","secondsLeft":42}"#,
                Connection::Pairing {
                    seconds_left: Some(42),
                },
            ),
            (
                r#"{"state":"pairing"}"#,
                Connection::Pairing { seconds_left: None },
            ),
            (
                r#"{"state":"pairingCode","code":"123456"}"#,
                Connection::PairingCode {
                    code: "123456".into(),
                },
            ),
            (
                r#"{"state":"connecting","phone":null}"#,
                Connection::Connecting {
                    phone: None,
                    just_paired: false,
                },
            ),
            (
                r#"{"state":"connecting","phone":"Anna","justPaired":true}"#,
                Connection::Connecting {
                    phone: Some("Anna".into()),
                    just_paired: true,
                },
            ),
            (
                r#"{"state":"carPlay","phone":"iPhone","inFront":false}"#,
                Connection::CarPlay {
                    phone: "iPhone".into(),
                    in_front: false,
                },
            ),
        ] {
            let parsed: ConnectionJson = serde_json::from_str(json).unwrap();
            let model: HomeModel = ModelJson {
                connection: parsed,
                ..serde_json::from_str(MODEL).unwrap()
            }
            .into();
            assert_eq!(model.connection, expected, "{json}");
        }
        assert!(serde_json::from_str::<ModelJson>(r#"{"receiverName": "x"}"#).is_err());
        let car = MODEL.replace(r#""deviceNoun": "TV""#, r#""deviceNoun": "car""#);
        let model: HomeModel = serde_json::from_str::<ModelJson>(&car).unwrap().into();
        assert_eq!(model.device, Device::Car);
        let other = MODEL.replace(r#""deviceNoun": "TV""#, r#""deviceNoun": "fridge""#);
        assert!(serde_json::from_str::<ModelJson>(&other).is_err());
        let keyed = MODEL.replace(
            r#""platformSettings": "Device report""#,
            r#""platformSettings": "settings.platform.device-report""#,
        );
        let model: HomeModel = serde_json::from_str::<ModelJson>(&keyed).unwrap().into();
        assert_eq!(
            model
                .platform_settings
                .map(|label| label.render(Language::French)),
            Some(carplay_ui::i18n::text(
                Language::French,
                "settings.platform.device-report",
                &[]
            )),
            "a key is the catalog's message, in the screen's language"
        );
    }

    /// Problems and status lines as HomeModel.kt writes them: catalog messages with the
    /// values of their placeholders, a name as text and a count as a number.
    #[test]
    fn messages_arrive_with_their_placeholders() {
        let json = MODEL
            .replace(
                r#""findings": []"#,
                r#""findings": [{"id": "pair-again",
                    "title": {"key": "main.connecting.title-named", "args": {"phone": "Anna *1*"}},
                    "detail": {"key": "problems.more", "args": {"count": 2}},
                    "fixable": false, "technical": "AA:BB"}]"#,
            )
            .replace(
                r#""connection": {"state": "idle"}"#,
                r#""connection": {"state": "starting", "text": {"key": "status.stopping"}}"#,
            );
        let model: HomeModel = serde_json::from_str::<ModelJson>(&json).unwrap().into();
        let finding = &model.findings[0];
        assert_eq!(
            finding.title.render(Language::English),
            "Connecting to Anna *1*"
        );
        assert_eq!(finding.detail.render(Language::English), "2 more");
        assert_eq!(finding.technical, "AA:BB");
        assert_eq!(
            model.connection,
            Connection::Starting(Text::message("status.stopping"))
        );
        let unknown = json.replace(r#""args": {"count": 2}"#, r#""args": {"count": 2}, "x": 1"#);
        assert!(
            serde_json::from_str::<ModelJson>(&unknown).is_err(),
            "a message has a key and its arguments only"
        );
    }

    #[test]
    fn taps_become_actions() {
        let mut host = host();
        let frame = tap(&mut host, "Pair a new iPhone");
        assert_eq!(frame.actions, [ActionJson::OpenPairing]);
        assert!(!frame.back, "the main page leaves Back to Android");
        tap(&mut host, "Settings");
        assert_eq!(*host.ui().page(), Page::Settings);
        let frame = tap(&mut host, "Device report");
        assert_eq!(frame.actions, [ActionJson::OpenPlatformSettings]);
        assert!(frame.back);
        let json = serde_json::to_value(&frame).unwrap();
        assert_eq!(
            json["actions"],
            serde_json::json!([{ "type": "openPlatformSettings" }])
        );
        assert_eq!(json["back"], true);
        assert!(json.get("repaintMs").is_some());
    }

    /// The label of the control with keyboard focus.
    fn focused(host: &Host) -> Option<String> {
        let id = host.ctx.memory(egui::Memory::focused)?;
        let rect = host.ctx.read_response(id)?.rect;
        host.ui()
            .targets()
            .iter()
            .find(|t| t.rect == rect)
            .map(|t| t.label.clone())
    }

    /// A key pressed and let go in separate frames, as a remote sends them.
    fn press(host: &mut Host, code: i32) {
        host.key(code, true, false, 0, false);
        frames(host, 1);
        host.key(code, false, false, 0, false);
        frames(host, 2);
    }

    #[test]
    fn the_remote_moves_the_focus_into_the_next_page() {
        let mut host = host();
        press(&mut host, 20);
        assert_eq!(focused(&host).as_deref(), Some("Pair a new iPhone"));
        for arrow in [22, 19, 22, 19] {
            if focused(&host).as_deref() == Some("Settings") {
                break;
            }
            press(&mut host, arrow);
        }
        assert_eq!(focused(&host).as_deref(), Some("Settings"));
        press(&mut host, 23);
        assert_eq!(*host.ui().page(), Page::Settings);
        assert_eq!(focused(&host).as_deref(), Some("Name"));
    }

    #[test]
    fn back_and_arrows_work_the_pages() {
        let mut host = host();
        tap(&mut host, "Settings");
        assert!(host.key(4, true, false, 0, false), "Back is Escape");
        host.key(4, false, false, 0, false);
        let frame = host.frame().json.clone();
        assert_eq!(*host.ui().page(), Page::Home);
        assert!(!frame.back);
        // The remote's arrows and OK: the first arrow focuses the main control.
        host.key(20, true, false, 0, false);
        let (mut actions, _) = frames(&mut host, 1);
        host.key(20, false, false, 0, false);
        actions.extend(frames(&mut host, 2).0);
        host.key(23, true, false, 0, false);
        actions.extend(frames(&mut host, 1).0);
        host.key(23, false, false, 0, false);
        actions.extend(frames(&mut host, 2).0);
        assert_eq!(actions, [ActionJson::OpenPairing]);
        // Keys the screen has no use for go to Android.
        assert!(!host.key(24, true, false, 0, false), "volume up");
    }

    /// Input that reaches the home screen just as CarPlay takes the screen, before the home
    /// screen has drawn it, is not acted on when it is drawn next (at once, or when the home
    /// screen comes back): it was meant for the page just left.
    #[test]
    fn input_not_drawn_before_carplay_takes_the_screen_is_dropped() {
        let mut host = host();
        // Down focuses "Pair a new iPhone"; OK pressed on it.
        press(&mut host, 20);
        assert_eq!(focused(&host).as_deref(), Some("Pair a new iPhone"));
        host.key(23, true, false, 0, false);
        host.reset();
        // Android lets go of a held key when the focus leaves the window.
        host.key(23, false, false, 0, false);
        assert_eq!(frames(&mut host, 2).0, []);
        // A tap on Settings, down and up.
        let target = host
            .ui()
            .targets()
            .iter()
            .find(|t| t.label == "Settings")
            .expect("Settings")
            .rect;
        let ppp = host.pixels_per_point();
        let (x, y) = (target.center().x * ppp, target.center().y * ppp);
        host.touch(TouchAction::Down, x, y);
        host.touch(TouchAction::Up, x, y);
        host.reset();
        assert_eq!(frames(&mut host, 2).0, []);
        assert_eq!(*host.ui().page(), Page::Home);
        // Input made now is acted on: OK is not taken for a repeat of the dropped press.
        let frame = tap(&mut host, "Pair a new iPhone");
        assert_eq!(frame.actions, [ActionJson::OpenPairing]);
        press(&mut host, 20);
        let (mut actions, _) = frames(&mut host, 1);
        host.key(23, true, false, 0, false);
        actions.extend(frames(&mut host, 1).0);
        host.key(23, false, false, 0, false);
        actions.extend(frames(&mut host, 2).0);
        assert_eq!(actions, [ActionJson::OpenPairing], "{:?}", focused(&host));
    }

    /// The model with this connection (JSON as `HomeModel.kt` writes it).
    fn host_with(connection: &str) -> Host {
        let mut host = host();
        let json = MODEL.replace(r#"{"state": "idle"}"#, connection);
        assert!(host.set_model_json(&json).unwrap());
        frames(&mut host, 2);
        host
    }

    fn labels(host: &Host) -> Vec<String> {
        host.ui()
            .targets()
            .iter()
            .map(|t| t.label.clone())
            .collect()
    }

    #[test]
    fn the_screen_given_to_android_offers_back_to_carplay() {
        // The app's model after the dock's Android icon (or Back held), also once the phone
        // has torn its picture down: CarPlay is running, with Back to CarPlay and Disconnect.
        let mut host = host_with(r#"{"state":"carPlay","phone":"Anna's iPhone","inFront":false}"#);
        let shown = labels(&host);
        assert!(shown.iter().any(|l| l == "Back to CarPlay"), "{shown:?}");
        assert!(shown.iter().any(|l| l == "Disconnect"), "{shown:?}");
        let frame = tap(&mut host, "Back to CarPlay");
        assert_eq!(frame.actions, [ActionJson::ReturnToCarPlay]);
        // Back belongs to the screen and goes back to CarPlay, as Escape does on Linux (a
        // TV remote's Back, too).
        assert!(
            frame.back,
            "Back stays with the screen while CarPlay is behind it"
        );
        assert!(host.key(4, true, false, 0, false));
        let (mut back, _) = frames(&mut host, 1);
        host.key(4, false, false, 0, false);
        back.extend(frames(&mut host, 2).0);
        assert_eq!(back, [ActionJson::ReturnToCarPlay]);
        // The remote's first arrow lands on Back to CarPlay.
        let mut host = host_with(r#"{"state":"carPlay","phone":"Anna's iPhone","inFront":false}"#);
        press(&mut host, 20);
        assert_eq!(focused(&host).as_deref(), Some("Back to CarPlay"));
    }

    #[test]
    fn a_session_whose_picture_has_not_come_waits_for_it() {
        // The phone has the screen and its picture is on the way: no Back to CarPlay, and
        // Back leaves the app.
        let mut host = host_with(r#"{"state":"carPlay","phone":"Anna's iPhone","inFront":true}"#);
        let shown = labels(&host);
        assert!(!shown.iter().any(|l| l == "Back to CarPlay"), "{shown:?}");
        assert!(shown.iter().any(|l| l == "Disconnect"), "{shown:?}");
        assert!(!host.frame().json.back);
    }

    #[test]
    fn actions_serialize_for_the_app() {
        let save = ActionJson::from(HomeAction::SaveSettings(Settings {
            name: "Car".into(),
            screen: Some(ScreenSize {
                width: 1280,
                height: 720,
            }),
            screen_automatic: false,
            language: LanguageSetting::Chosen(Language::PortugueseBrazil),
        }));
        assert_eq!(
            serde_json::to_string(&save).unwrap(),
            r#"{"type":"saveSettings","name":"Car","screen":{"width":1280,"height":720},"screenAutomatic":false,"language":"pt-BR"}"#
        );
        assert_eq!(
            serde_json::to_string(&ActionJson::from(HomeAction::Forget("AA".into()))).unwrap(),
            r#"{"type":"forget","address":"AA"}"#
        );
        assert_eq!(
            serde_json::to_string(&ActionJson::from(HomeAction::ReturnToCarPlay)).unwrap(),
            r#"{"type":"returnToCarPlay"}"#
        );
        // MainActivity.onAction: "restart" stops and starts the receiver, "quit" closes the app.
        assert_eq!(
            serde_json::to_string(&ActionJson::from(HomeAction::Restart)).unwrap(),
            r#"{"type":"restart"}"#
        );
        assert_eq!(
            serde_json::to_string(&ActionJson::from(HomeAction::Quit)).unwrap(),
            r#"{"type":"quit"}"#
        );
    }

    #[test]
    fn keys_that_type_are_used_only_in_a_text_setting() {
        let mut host = host();
        // KEYCODE_1 with its character, as a remote's digit key sends it, and a comma.
        assert!(
            !host.key(8, true, false, u32::from('1'), false),
            "main page"
        );
        assert!(!host.key(8, false, false, u32::from('1'), false));
        assert!(!host.key(55, true, false, u32::from(','), false));
        assert!(
            host.key(62, true, false, u32::from(' '), false),
            "Space presses"
        );
        host.key(62, false, false, u32::from(' '), false);
        frames(&mut host, 2);
        tap(&mut host, "Settings");
        tap(&mut host, "Name");
        assert!(matches!(host.ui().page(), Page::Edit(_)));
        assert!(
            host.key(8, true, false, u32::from('1'), false),
            "typed into the name"
        );
        assert!(host.key(55, true, false, u32::from(','), false));
    }

    #[test]
    fn keys_that_type_mark_a_keyboard() {
        assert_eq!(android_key(29), Some(EguiKey::A));
        assert_eq!(android_key(54), Some(EguiKey::Z));
        assert_eq!(android_key(7), Some(EguiKey::Num0));
        assert_eq!(android_key(16), Some(EguiKey::Num9));
        assert_eq!(android_key(25), None, "volume down");
    }
}
