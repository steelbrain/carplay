//! Touches and keys from the app, as HID reports for the phone.
//!
//! The app reports each finger (slot 0 or 1) in view coordinates with the view's size; the
//! CarPlay screen is fitted into the view (letterboxed if the aspect ratios differ), and
//! points are mapped to screen pixels. A finger that lands on a black bar is ignored until it
//! lifts; one that started on the picture keeps reporting, clamped to its edge.
//!
//! D-pad, select, back, menu and channel keys play the CarPlay knob through
//! [`carplay_airplay::knob::KnobMapper`] (the app passes each key-down and key-up, see
//! [`knob_key`]); media keys and Siri are pressed and released at once ([`Key`]).

use carplay_airplay::hid::{self, MediaButton, Touch};
use carplay_airplay::knob::KnobKey;
use carplay_airplay::session::{SessionHandle, SiriAction};
use carplay_media::layout::Letterbox;

/// Finger slots, and whether each is down on the picture or on a black bar.
#[derive(Debug, Clone, Default)]
pub struct Fingers {
    touches: [Touch; hid::MAX_FINGERS],
    on_picture: [bool; hid::MAX_FINGERS],
    on_bars: [bool; hid::MAX_FINGERS],
}

/// One finger's change, in view coordinates.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct TouchInput {
    /// Slot, 0 or 1.
    pub finger: u8,
    /// Touching (down or moving) or lifted.
    pub down: bool,
    /// View x.
    pub x: f32,
    /// View y.
    pub y: f32,
    /// View width.
    pub view_width: u32,
    /// View height.
    pub view_height: u32,
}

impl Fingers {
    /// Lifts every finger (a new session, or the screen went away).
    pub fn reset(&mut self) {
        *self = Self::default();
    }

    /// Lifts every finger, as [`Fingers::reset`], and returns the report that lifts the
    /// fingers down on the phone, if any are.
    pub fn lift(&mut self) -> Option<[u8; hid::TOUCH_REPORT_LEN]> {
        let held = self.touches.iter().any(|touch| touch.down);
        for touch in &mut self.touches {
            touch.down = false;
        }
        let report = held.then(|| hid::touchscreen_report(&self.touches));
        self.reset();
        report
    }

    /// Applies a change and returns the report to send, if any. `screen` is the CarPlay
    /// screen size in pixels.
    pub fn apply(
        &mut self,
        input: TouchInput,
        screen: (u16, u16),
    ) -> Option<[u8; hid::TOUCH_REPORT_LEN]> {
        let slot = usize::from(input.finger);
        if slot >= hid::MAX_FINGERS {
            return None;
        }
        let fit = Letterbox::fit(
            u32::from(screen.0),
            u32::from(screen.1),
            input.view_width,
            input.view_height,
        )?;
        let (x, y) = (f64::from(input.x), f64::from(input.y));
        if self.on_bars[slot] {
            // Landed on a bar: ignored until it lifts.
            if !input.down {
                self.on_bars[slot] = false;
            }
            return None;
        }
        let point = if self.on_picture[slot] {
            fit.map_clamped(x, y)
        } else if input.down {
            // A new touch: only on the picture.
            let Some(point) = fit.map(x, y) else {
                self.on_bars[slot] = true;
                return None;
            };
            self.on_picture[slot] = true;
            point
        } else {
            return None;
        };
        if !input.down {
            self.on_picture[slot] = false;
        }
        self.touches[slot] = Touch {
            down: input.down,
            x: point.0,
            y: point.1,
        };
        Some(hid::touchscreen_report(&self.touches))
    }
}

/// The knob key for the app's code: 1 up, 2 down, 3 left, 4 right, 5 rotate left
/// (channel down), 6 rotate right (channel up), 7 select, 8 back, 9 home (a menu key).
pub fn knob_key(code: i32) -> Option<KnobKey> {
    Some(match code {
        1 => KnobKey::Up,
        2 => KnobKey::Down,
        3 => KnobKey::Left,
        4 => KnobKey::Right,
        5 => KnobKey::RotateLeft,
        6 => KnobKey::RotateRight,
        7 => KnobKey::Select,
        8 => KnobKey::Back,
        9 => KnobKey::Home,
        _ => return None,
    })
}

/// Buttons the app forwards that are pressed and released at once (the numbers are the
/// JNI codes).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Key {
    /// Siri button press.
    Siri,
    /// Play or pause.
    PlayPause,
    /// Next track.
    Next,
    /// Previous track.
    Previous,
}

impl Key {
    /// From the app's code: 3 Siri, 4 play/pause, 5 next, 6 previous (home and back are
    /// knob keys, see [`knob_key`]).
    pub fn from_code(code: i32) -> Option<Self> {
        Some(match code {
            3 => Self::Siri,
            4 => Self::PlayPause,
            5 => Self::Next,
            6 => Self::Previous,
            _ => return None,
        })
    }

    /// Sends the key to the phone: a Siri button press or a media button, pressed and
    /// released.
    pub fn send(self, handle: &SessionHandle) {
        let media = |button: MediaButton| {
            handle.send_hid_report(
                hid::uuid::MEDIA_BUTTONS,
                &hid::media_buttons_report(Some(button)),
            );
            handle.send_hid_report(hid::uuid::MEDIA_BUTTONS, &hid::media_buttons_report(None));
        };
        match self {
            Self::Siri => {
                handle.request_siri(SiriAction::ButtonDown);
                handle.request_siri(SiriAction::ButtonUp);
            }
            Self::PlayPause => media(MediaButton::PlayPause),
            Self::Next => media(MediaButton::Next),
            Self::Previous => media(MediaButton::Previous),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn touch(finger: u8, down: bool, x: f32, y: f32) -> TouchInput {
        TouchInput {
            finger,
            down,
            x,
            y,
            view_width: 1600,
            view_height: 1200,
        }
    }

    /// 800x480 fitted into 1600x1200: scale 2, picture at y 120..1080.
    const SCREEN: (u16, u16) = (800, 480);

    #[test]
    fn maps_view_points_to_screen_pixels() {
        let mut fingers = Fingers::default();
        let report = fingers.apply(touch(0, true, 200.0, 520.0), SCREEN).unwrap();
        // Finger 0: down, x 100, y 200 (little-endian).
        assert_eq!(&report[..6], &[0, 1, 100, 0, 200, 0]);
        // Finger 1 untouched.
        assert_eq!(&report[6..], &[1, 0, 0, 0, 0, 0]);
    }

    #[test]
    fn touches_on_the_bars_are_ignored_until_lifted() {
        let mut fingers = Fingers::default();
        assert!(fingers.apply(touch(0, true, 200.0, 50.0), SCREEN).is_none());
        assert!(
            fingers
                .apply(touch(0, true, 200.0, 500.0), SCREEN)
                .is_none()
        );
        assert!(
            fingers
                .apply(touch(0, false, 200.0, 500.0), SCREEN)
                .is_none()
        );
        // The next touch on the picture counts.
        assert!(
            fingers
                .apply(touch(0, true, 200.0, 500.0), SCREEN)
                .is_some()
        );
    }

    #[test]
    fn drags_off_the_picture_are_clamped_and_lifts_reported() {
        let mut fingers = Fingers::default();
        fingers.apply(touch(1, true, 800.0, 600.0), SCREEN).unwrap();
        let moved = fingers
            .apply(touch(1, true, 800.0, 1190.0), SCREEN)
            .unwrap();
        assert_eq!(&moved[6..], &[1, 1, 0x90, 0x01, 0xDF, 0x01]); // x 400, y 479
        let lifted = fingers
            .apply(touch(1, false, 800.0, 1190.0), SCREEN)
            .unwrap();
        assert_eq!(lifted[7], 0);
        // A move after the lift (stale event) is ignored.
        assert!(
            fingers
                .apply(touch(1, false, 800.0, 600.0), SCREEN)
                .is_none()
        );
    }

    #[test]
    fn lifting_reports_only_fingers_that_are_down() {
        let mut fingers = Fingers::default();
        assert!(fingers.lift().is_none());
        fingers.apply(touch(0, true, 200.0, 520.0), SCREEN).unwrap();
        let lifted = fingers.lift().unwrap();
        assert_eq!(&lifted[..6], &[0, 0, 100, 0, 200, 0]);
        assert!(fingers.lift().is_none());
        // The finger's own release after it is stale.
        assert!(
            fingers
                .apply(touch(0, false, 200.0, 520.0), SCREEN)
                .is_none()
        );
    }

    #[test]
    fn rejects_bad_slots_and_sizes() {
        let mut fingers = Fingers::default();
        assert!(fingers.apply(touch(2, true, 1.0, 600.0), SCREEN).is_none());
        let mut zero = touch(0, true, 1.0, 1.0);
        zero.view_width = 0;
        assert!(fingers.apply(zero, SCREEN).is_none());
    }

    #[test]
    fn key_codes() {
        assert_eq!(Key::from_code(3), Some(Key::Siri));
        assert_eq!(Key::from_code(6), Some(Key::Previous));
        assert_eq!(Key::from_code(1), None);
        assert_eq!(Key::from_code(0), None);
    }

    #[test]
    fn knob_key_codes() {
        assert_eq!(knob_key(1), Some(KnobKey::Up));
        assert_eq!(knob_key(4), Some(KnobKey::Right));
        assert_eq!(knob_key(5), Some(KnobKey::RotateLeft));
        assert_eq!(knob_key(7), Some(KnobKey::Select));
        assert_eq!(knob_key(8), Some(KnobKey::Back));
        assert_eq!(knob_key(9), Some(KnobKey::Home));
        assert_eq!(knob_key(0), None);
        assert_eq!(knob_key(10), None);
    }
}
