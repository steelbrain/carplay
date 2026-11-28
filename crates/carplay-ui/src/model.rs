//! What the home screen shows ([`HomeModel`]) and what it asks the app to do
//! ([`HomeAction`]). Plain data, so any platform can build and consume it.

use crate::i18n::{Language, LanguageSetting, Message, Text};

/// Everything the home screen shows. The app builds it from its own state and passes it to
/// [`HomeUi::show`](crate::HomeUi::show) every frame; it never changes it behind the app's
/// back.
#[derive(Debug, Clone, PartialEq, Eq)]
// Independent facts the app reports (Bluetooth, appearance, Quit, where the code is confirmed),
// not a state machine in disguise.
#[allow(clippy::struct_excessive_bools)]
pub struct HomeModel {
    /// The receiver's name: the CarPlay and Bluetooth name iPhones show.
    pub receiver_name: String,
    /// Where the receiver is with iPhones.
    pub connection: Connection,
    /// iPhones that have paired with this receiver, connected ones first.
    pub phones: Vec<PairedPhone>,
    /// The settings in effect.
    pub settings: Settings,
    /// Problems that stop the receiver from working fully.
    pub findings: Vec<Finding>,
    /// Bluetooth is running. Without it new iPhones cannot pair.
    pub bluetooth: bool,
    /// Dark appearance (the default for car screens).
    pub dark: bool,
    /// Offer a Quit button (for a fullscreen window with no other way to close it).
    pub can_quit: bool,
    /// How long "Pair a new iPhone" lets new iPhones find the receiver, in seconds: the
    /// full circle of the pairing countdown and the time the guidance quotes.
    pub pairing_window_secs: u32,
    /// The label of a last row in Settings that opens the platform's own page (on Android:
    /// the device report and the log, `settings.platform.device-report`), or `None` for no
    /// such row. Pressing it gives [`HomeAction::OpenPlatformSettings`].
    pub platform_settings: Option<Text>,
    /// The kind of device the receiver runs on, which the screens name: "this car" or
    /// "this TV".
    pub device: Device,
    /// The name iPhones list under Available Cars while they pair, when it is not
    /// [`receiver_name`](Self::receiver_name): Android may refuse to give the device's
    /// Bluetooth the receiver name. `None`: the receiver name.
    pub pairing_name: Option<String>,
    /// The code an iPhone shows while it pairs must be confirmed on this device too, in the
    /// platform's own dialog (Android: an app cannot confirm it). The code card then says to tap
    /// *Pair* here first. `false` where the receiver confirms by itself (Linux).
    pub confirm_code_here: bool,
    /// The system's language, which [`LanguageSetting::Automatic`] stands for (Linux:
    /// `LC_ALL`, else `LC_MESSAGES`, else `LANG`; Android: the app's or the system's
    /// locale), mapped with [`Language::from_locale`]: English when the screens do not
    /// speak it.
    pub system_language: Language,
}

impl HomeModel {
    /// The name iPhones list while they pair ([`pairing_name`](Self::pairing_name), else
    /// the receiver name).
    pub fn pairing_name(&self) -> &str {
        self.pairing_name.as_deref().unwrap_or(&self.receiver_name)
    }

    /// The language the screens are in: the Language setting, or the system's.
    pub fn language(&self) -> Language {
        self.settings.language.resolve(self.system_language)
    }
}

impl Default for HomeModel {
    fn default() -> Self {
        Self {
            receiver_name: "CarPlay".to_owned(),
            connection: Connection::Starting(Text::message("status.starting")),
            phones: Vec::new(),
            settings: Settings::default(),
            findings: Vec::new(),
            bluetooth: true,
            dark: true,
            can_quit: false,
            pairing_window_secs: 180,
            platform_settings: None,
            device: Device::Car,
            pairing_name: None,
            confirm_code_here: false,
            system_language: Language::English,
        }
    }
}

/// The kind of device the receiver runs on. The screens name it in whole sentences ("What
/// iPhones call this car."), so each such sentence has a message per kind, its key ending
/// in `.car` or `.tv`, never a noun put into one sentence.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum Device {
    /// A car's screen: Linux, and the Android head-unit app.
    #[default]
    Car,
    /// A television: the Android TV app.
    Tv,
}

impl Device {
    /// The message for this kind of device: `car` (a key ending in `.car`) or `tv` (the same
    /// key ending in `.tv`).
    pub const fn pick(self, car: &'static str, tv: &'static str) -> &'static str {
        match self {
            Self::Car => car,
            Self::Tv => tv,
        }
    }
}

/// Where the receiver is with iPhones.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Connection {
    /// Starting, restarting or stopping; the text says which, e.g. `status.starting`
    /// ("Starting").
    Starting(Text),
    /// Something stopped the receiver that nothing on this screen can fix; the first of
    /// [`HomeModel::findings`] says what. Only Quit is left.
    Stopped,
    /// Waiting for a paired iPhone; new iPhones cannot find the receiver right now.
    Idle,
    /// New iPhones can find the receiver over Bluetooth and pair. This is the only time they
    /// can: for [`HomeModel::pairing_window_secs`] after "Pair a new iPhone", and on first
    /// run until an iPhone connects.
    Pairing {
        /// Seconds until pairing closes; `None` while it stays open until an iPhone
        /// connects (first run).
        seconds_left: Option<u32>,
    },
    /// An iPhone is pairing and shows a code to confirm.
    PairingCode {
        /// The six-digit code, e.g. `"123456"`.
        code: String,
    },
    /// An iPhone paired or was reached; CarPlay is being set up.
    Connecting {
        /// The iPhone's name, when known.
        phone: Option<String>,
        /// It paired just now, in a pairing window: the pairing guide shows its last step
        /// (the iPhone asks to connect to CarPlay). `false`: an iPhone that paired before is
        /// reconnecting, and the screen just says it is connecting.
        just_paired: bool,
    },
    /// A CarPlay session is running.
    CarPlay {
        /// The iPhone's name (`"iPhone"` until it says).
        phone: String,
        /// CarPlay is meant to be on screen. `false` while the home screen was opened from
        /// CarPlay's dock: it then offers "Back to CarPlay" and "Disconnect". `true` with the
        /// home screen visible means CarPlay has not sent its first picture yet.
        in_front: bool,
    },
}

/// An iPhone that paired with this receiver.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PairedPhone {
    /// Display name, e.g. "Anna's iPhone".
    pub name: String,
    /// Bluetooth address, `AA:BB:CC:DD:EE:FF`. Identifies the phone in
    /// [`HomeAction::Forget`].
    pub address: String,
    /// Running CarPlay right now.
    pub connected: bool,
    /// The receiver also holds this phone's CarPlay pairing key, which Forget removes too.
    pub carplay_key: bool,
}

/// Settings the home screen can change. A `None` field is not offered on this platform.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Settings {
    /// The receiver's name: shown on the iPhone in Settings > General > CarPlay, used as the
    /// Bluetooth name while pairing is open and as the name of the receiver's own Wi-Fi
    /// network.
    pub name: String,
    /// The CarPlay screen size in pixels.
    pub screen: Option<ScreenSize>,
    /// The receiver picks the screen size itself (on Linux without a desktop: the screen's
    /// own resolution) rather than using one chosen here. Shown as "Automatic", the first
    /// screen size offered; choosing a size turns it off, choosing Automatic back on.
    pub screen_automatic: bool,
    /// The language of the screens. Saving a new one changes the language at once, and
    /// restarts nothing ([`Settings::restarts`]).
    pub language: LanguageSetting,
}

impl Settings {
    /// Whether saving these settings over `before` restarts Wi-Fi and Bluetooth: a change
    /// of anything but the language, which applies at once.
    pub fn restarts(&self, before: &Self) -> bool {
        // Every field, so that a new setting has to say whether it restarts.
        let Self {
            name,
            screen,
            screen_automatic,
            language: _,
        } = self;
        (name, screen, screen_automatic) != (&before.name, &before.screen, &before.screen_automatic)
    }
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            name: "CarPlay".to_owned(),
            screen: Some(ScreenSize {
                width: 800,
                height: 480,
            }),
            screen_automatic: false,
            language: LanguageSetting::Automatic,
        }
    }
}

/// A screen size in pixels.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct ScreenSize {
    /// Width in pixels.
    pub width: u16,
    /// Height in pixels.
    pub height: u16,
}

/// Screen sizes offered in settings (common car screens). The current size is offered too
/// when it is not one of these.
pub const SCREEN_SIZES: [ScreenSize; 6] = [
    ScreenSize {
        width: 800,
        height: 480,
    },
    ScreenSize {
        width: 1024,
        height: 600,
    },
    ScreenSize {
        width: 1280,
        height: 480,
    },
    ScreenSize {
        width: 1280,
        height: 720,
    },
    ScreenSize {
        width: 1920,
        height: 720,
    },
    ScreenSize {
        width: 1920,
        height: 1080,
    },
];

/// A problem found on this machine, e.g. a missing permission. Written for a driver: plain
/// words up front, the technical part in [`Finding::technical`].
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Finding {
    /// Stable identifier, e.g. `"bluetooth-unavailable"`.
    pub id: String,
    /// What is wrong, in a few plain words: "Wi-Fi is turned off".
    pub title: Text,
    /// One or two plain sentences: what it stops, and what to do (press Fix, flip a
    /// switch). Words between asterisks are shown in semibold, as the iPhone's and
    /// Android's buttons are: "Press Fix, then choose `*Allow*`." `**` shows one asterisk,
    /// for a name or network name with one in it; a placeholder's value is shown as it is.
    pub detail: Text,
    /// [`HomeAction::FixProblems`] can fix it.
    pub fixable: bool,
    /// For whoever fixes it by hand: the exact error, a command, a path. Shown only behind
    /// "Details", as it is (in English, like the log and `carplay check`); empty for none.
    pub technical: String,
}

/// Something the user asked for on the home screen. The app carries it out and updates the
/// [`HomeModel`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HomeAction {
    /// Open Bluetooth pairing so a new iPhone can pair.
    OpenPairing,
    /// Give the screen back to the running CarPlay session.
    ReturnToCarPlay,
    /// End the running CarPlay session.
    Disconnect,
    /// Forget the iPhone with this Bluetooth address: its Bluetooth pairing, and its CarPlay
    /// pairing key when [`PairedPhone::carplay_key`] is set. Disconnect it first if it is
    /// connected.
    Forget(String),
    /// Save and apply these settings.
    SaveSettings(Settings),
    /// Fix the findings marked [`Finding::fixable`].
    FixProblems,
    /// Stop the receiver and start it again (Linux: the program starts its own file again;
    /// Android: the service stops and starts, and the app stays open).
    Restart,
    /// Stop the receiver.
    Quit,
    /// Open the platform's own page ([`HomeModel::platform_settings`]).
    OpenPlatformSettings,
}

/// Longest name, in bytes: also the longest Wi-Fi network name, which carries it.
pub const MAX_NAME_BYTES: usize = 32;

/// Why a name cannot be used, in the words the name's field shows, or `None` if it can.
pub fn name_problem(text: &str) -> Option<Message> {
    if text.trim().is_empty() {
        return Some(Message::new("settings.name.empty"));
    }
    if text.len() > MAX_NAME_BYTES {
        return Some(if text.chars().count() > MAX_NAME_BYTES {
            Message::new("settings.name.too-many").with("count", MAX_NAME_BYTES)
        } else {
            Message::new("settings.name.too-long")
        });
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_are_checked_like_the_configuration() {
        assert_eq!(name_problem("My Car"), None);
        assert!(name_problem("").is_some());
        assert!(name_problem("   ").is_some());
        assert_eq!(name_problem(&"x".repeat(32)), None);
        let problem = |name: &str| name_problem(name).map(|p| p.render(Language::English));
        assert_eq!(
            problem(&"x".repeat(33)).as_deref(),
            Some("Use at most 32 characters.")
        );
        // 17 two-byte letters: 17 characters but 34 bytes.
        assert!(problem(&"é".repeat(17)).is_some_and(|p| p.starts_with("Too long")));
    }
}
