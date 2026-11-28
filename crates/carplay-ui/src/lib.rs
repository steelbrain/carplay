//! The receiver's home screen, shared by every platform that shows one.
//!
//! The app describes what to show in a [`HomeModel`] (status, paired iPhones, settings,
//! problems) and [`HomeUi::show`] paints it with egui and returns the [`HomeAction`]s the
//! user asked for. The crate has no platform code: Linux paints egui's meshes with SDL's
//! renderer (`carplay-media`), Android with `egui_glow`.
//!
//! ```
//! use carplay_ui::{HomeModel, HomeUi};
//!
//! let ctx = egui::Context::default();
//! let mut home = HomeUi::new();
//! let model = HomeModel::default();
//! let mut raw = egui::RawInput::default();
//! raw.screen_rect = Some(egui::Rect::from_min_size(
//!     egui::Pos2::ZERO,
//!     egui::vec2(800.0, 480.0),
//! ));
//! let mut actions = Vec::new();
//! let mut output = ctx.run_pass(raw, |ctx| actions = home.show(ctx, &model));
//! // Upload `output.textures_delta.set` to the GPU (or SDL), then draw:
//! let meshes = ctx.tessellate(std::mem::take(&mut output.shapes), output.pixels_per_point);
//! # let _ = meshes;
//! # output.drop_without_applying_deltas();
//! assert!(actions.is_empty());
//! ```
//!
//! # Pages
//!
//! - Home: the receiver's name, a settings button, the first problem (with Fix), what the
//!   receiver is doing with the action that fits ("Pair a new iPhone", "Back to CarPlay",
//!   "Disconnect"), and the paired iPhones. While an iPhone pairs, numbered steps walk
//!   through it (Bluetooth and Wi-Fi on, Settings > General > CarPlay, the car's name, the
//!   code, Connect to CarPlay), with the countdown, the code, and what to try if the name
//!   does not show up.
//! - Settings: name and screen size, each with a one-line explanation;
//!   Save; Quit.
//! - A text setting, with an on-screen keyboard until a physical key that types is pressed.
//! - Screen size choices, one paired iPhone (with Forget and a confirmation), and the
//!   problems, each with one action and its technical details behind "Details".
//!
//! # Input
//!
//! Touch and mouse work as usual; a control held down presses when let go, however long it
//! was held. Every control can also be reached with the arrow keys
//! (a D-pad or rotary knob mapped to arrows) or Tab, pressed with Enter or Space (once
//! while held), and Escape goes back one level, also while held (from the main page with
//! CarPlay running, back to CarPlay). A control that takes focus scrolls into view.
//! If no control has focus, the first arrow key focuses the page's main control. Text
//! that does not fit and holds no control (the pairing guide under a problem banner) takes
//! focus itself: Down or Tab scrolls it half its height a press, Up or Shift+Tab back, and
//! past its end the key moves on, as Android Automotive does for rotary controllers.
//!
//! # Look
//!
//! A drawn dusk (or daylight) backdrop, one font (IBM Plex Sans, embedded, SIL Open Font
//! License), one accent colour, dark unless [`HomeModel::dark`] is false; see
//! `docs/design/ui.md`. Names with characters the embedded fonts lack (Korean, Hebrew,
//! Arabic, kana beyond the Japanese catalog's, ...) use the system's fonts when the
//! platform passes them in ([`HomeUi::set_system_fonts`], [`SystemFonts`]); without them
//! they show as boxes. Sizes are in points: pass
//! [`pixels_per_point`] for the screen as the viewport's native pixels per point, so an
//! 800 x 480 screen gets 64-pixel targets and larger screens scale up.

mod background;
mod fonts;
mod home;
pub mod i18n;
mod keyboard;
mod model;
mod theme;
mod typeset;
mod widgets;

pub use egui;
pub use fonts::SystemFonts;
pub use home::{HomeUi, Page, TextField};
pub use i18n::{Arg, Language, LanguageSetting, Message, Text};
pub use model::{
    Connection, Device, Finding, HomeAction, HomeModel, MAX_NAME_BYTES, PairedPhone, SCREEN_SIZES,
    ScreenSize, Settings, name_problem,
};
pub use theme::{DESIGN_HEIGHT, DESIGN_WIDTH, pixels_per_point};
pub use widgets::Target;
