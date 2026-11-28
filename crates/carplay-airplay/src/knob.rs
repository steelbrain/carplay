//! Keys from a remote control, keyboard or game pad, turned into CarPlay knob reports.
//!
//! A car without a touchscreen drives CarPlay with a rotary knob: rotate, select and back
//! are the minimum, and a knob may also tilt (nudge) in four directions. [`KnobMapper`]
//! plays that knob from ordinary keys:
//!
//! | Key | Knob |
//! | --- | --- |
//! | Up / Down | tilt Y -127 / +127 for 80 ms, then centred; held, again after 500 ms and every 350 ms |
//! | Left / Right | rotate -1 / +1 ([`KnobLayout::Rotate`]), or tilt X like Up / Down ([`KnobLayout::Tilt`]) |
//! | RotateLeft / RotateRight (channel keys) | rotate -1 / +1, repeating like a tilt while held |
//! | Select | button 1 down on key-down, up on key-up |
//! | Back | AC Back press and release when let go within 800 ms; held 800 ms: [`KnobOutput::HostScreen`] instead |
//! | Home | AC Home press and release |
//!
//! A tilt must be ±127: the axes are absolute, so ±1 reads as centred. Every press gets a
//! separate release report. Sans-IO: the caller passes the time, sends each
//! [`KnobOutput::Report`] as a `hidSendReport` for [`crate::hid::uuid::KNOB`], and calls
//! [`KnobMapper::handle_timeout`] at [`KnobMapper::poll_timeout`].

use std::time::{Duration, Instant};

use crate::hid::KnobState;

/// How long a tilt is held before the centred report.
pub const TILT_HOLD: Duration = Duration::from_millis(80);
/// A held direction repeats after this long...
pub const REPEAT_DELAY: Duration = Duration::from_millis(500);
/// ...and then this often.
pub const REPEAT_INTERVAL: Duration = Duration::from_millis(350);
/// Holding Back this long asks for the receiver's own screen instead of sending Back.
pub const BACK_HOLD: Duration = Duration::from_millis(800);

/// A key that drives the knob.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum KnobKey {
    Up,
    Down,
    Left,
    Right,
    /// Rotate one detent counter-clockwise (for example Channel -).
    RotateLeft,
    /// Rotate one detent clockwise (for example Channel +).
    RotateRight,
    Select,
    Back,
    Home,
}

/// What Left and Right do.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum KnobLayout {
    /// Rotate (the default): every remote reaches everything, including the buttons on
    /// Apple Maps, which only rotation reaches.
    #[default]
    Rotate,
    /// Tilt X, so all four directions move spatially; rotation only from
    /// [`KnobKey::RotateLeft`] / [`KnobKey::RotateRight`].
    Tilt,
}

/// What the caller should do.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum KnobOutput {
    /// Send this knob report.
    Report(KnobState),
    /// Back was held: show the receiver's own screen (nothing goes to the phone).
    HostScreen,
}

/// A held direction or rotation.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Held {
    key: KnobKey,
    /// Next repeat.
    repeat_at: Instant,
}

/// Turns key presses and releases into knob reports.
#[derive(Debug, Clone, Default)]
pub struct KnobMapper {
    layout: KnobLayout,
    select: bool,
    /// The tilt being shown and when it centres.
    tilt: Option<((i8, i8), Instant)>,
    held: Option<Held>,
    /// When Back went down, while it is down and has not turned into a hold.
    back_down: Option<Instant>,
    /// The keys down, one bit each ([`KnobMapper::bit`]).
    down: u16,
}

impl KnobMapper {
    pub fn new(layout: KnobLayout) -> Self {
        Self {
            layout,
            ..Self::default()
        }
    }

    pub fn layout(&self) -> KnobLayout {
        self.layout
    }

    /// A key went down. Key repeats from the platform (a second down without an up) are
    /// ignored: held keys repeat on this mapper's own timing.
    pub fn key_down(&mut self, key: KnobKey, now: Instant) -> Vec<KnobOutput> {
        let mut out = Vec::new();
        if self.down & Self::bit(key) != 0 {
            return out;
        }
        self.down |= Self::bit(key);
        match key {
            KnobKey::Select => {
                if !self.select {
                    self.select = true;
                    out.push(self.report(0));
                }
            }
            KnobKey::Back => {
                self.back_down.get_or_insert(now);
            }
            KnobKey::Home => {
                out.push(KnobOutput::Report(KnobState {
                    home: true,
                    ..self.base()
                }));
                out.push(self.report(0));
            }
            _ => {
                if self.held.is_some_and(|h| h.key == key) {
                    return out;
                }
                self.held = Some(Held {
                    key,
                    repeat_at: now + REPEAT_DELAY,
                });
                self.step(key, now, &mut out);
            }
        }
        out
    }

    /// A key went up.
    pub fn key_up(&mut self, key: KnobKey, _now: Instant) -> Vec<KnobOutput> {
        let mut out = Vec::new();
        self.down &= !Self::bit(key);
        match key {
            KnobKey::Select => {
                if self.select {
                    self.select = false;
                    out.push(self.report(0));
                }
            }
            KnobKey::Back => {
                // Let go before the hold time: an ordinary Back.
                if self.back_down.take().is_some() {
                    out.push(KnobOutput::Report(KnobState {
                        back: true,
                        ..self.base()
                    }));
                    out.push(self.report(0));
                }
            }
            KnobKey::Home => {}
            _ => {
                if self.held.is_some_and(|h| h.key == key) {
                    self.held = None;
                }
            }
        }
        out
    }

    /// When [`handle_timeout`](Self::handle_timeout) has something to do.
    pub fn poll_timeout(&self) -> Option<Instant> {
        [
            self.tilt.map(|(_, until)| until),
            self.held.map(|h| h.repeat_at),
            self.back_down.map(|at| at + BACK_HOLD),
        ]
        .into_iter()
        .flatten()
        .min()
    }

    /// Centres a finished tilt, repeats a held key, and turns a long Back into
    /// [`KnobOutput::HostScreen`].
    pub fn handle_timeout(&mut self, now: Instant) -> Vec<KnobOutput> {
        let mut out = Vec::new();
        if let Some((_, until)) = self.tilt
            && now >= until
        {
            self.tilt = None;
            out.push(self.report(0));
        }
        if let Some(held) = self.held
            && now >= held.repeat_at
        {
            // Called late, the repeats missed are dropped rather than sent in a burst.
            let next = held.repeat_at + REPEAT_INTERVAL;
            self.held = Some(Held {
                key: held.key,
                repeat_at: if next > now {
                    next
                } else {
                    now + REPEAT_INTERVAL
                },
            });
            self.step(held.key, now, &mut out);
        }
        if let Some(at) = self.back_down
            && now >= at + BACK_HOLD
        {
            self.back_down = None;
            out.push(KnobOutput::HostScreen);
        }
        out
    }

    /// Forgets every held key (for example when the CarPlay view loses focus), returning
    /// the reports that release them on the phone.
    pub fn release_all(&mut self) -> Vec<KnobOutput> {
        let had = self.select || self.tilt.is_some();
        *self = Self::new(self.layout);
        if had {
            vec![self.report(0)]
        } else {
            Vec::new()
        }
    }

    /// One tilt or rotation step for `key`.
    fn step(&mut self, key: KnobKey, now: Instant, out: &mut Vec<KnobOutput>) {
        let tilt = |x: i8, y: i8| Some((x, y));
        let (tilt, wheel) = match (key, self.layout) {
            (KnobKey::Up, _) => (tilt(0, -127), 0),
            (KnobKey::Down, _) => (tilt(0, 127), 0),
            (KnobKey::Left, KnobLayout::Tilt) => (tilt(-127, 0), 0),
            (KnobKey::Right, KnobLayout::Tilt) => (tilt(127, 0), 0),
            (KnobKey::Left | KnobKey::RotateLeft, _) => (None, -1),
            (KnobKey::Right | KnobKey::RotateRight, _) => (None, 1),
            (KnobKey::Select | KnobKey::Back | KnobKey::Home, _) => return,
        };
        if let Some(xy) = tilt {
            self.tilt = Some((xy, now + TILT_HOLD));
            out.push(self.report(0));
        } else {
            out.push(self.report(wheel));
            out.push(self.report(0));
        }
    }

    /// `key`'s bit in [`KnobMapper::down`].
    fn bit(key: KnobKey) -> u16 {
        1 << key as u16
    }

    /// The buttons and tilt being held, with no rotation.
    fn base(&self) -> KnobState {
        let (x, y) = self.tilt.map_or((0, 0), |(xy, _)| xy);
        KnobState {
            select: self.select,
            home: false,
            back: false,
            x,
            y,
            wheel: 0,
        }
    }

    fn report(&self, wheel: i8) -> KnobOutput {
        KnobOutput::Report(KnobState {
            wheel,
            ..self.base()
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn state(x: i8, y: i8, wheel: i8) -> KnobOutput {
        KnobOutput::Report(KnobState {
            x,
            y,
            wheel,
            ..KnobState::default()
        })
    }

    fn centred() -> KnobOutput {
        state(0, 0, 0)
    }

    #[test]
    fn up_tilts_for_80_ms_then_centres() {
        let t = Instant::now();
        let mut knob = KnobMapper::default();
        assert_eq!(knob.key_down(KnobKey::Up, t), vec![state(0, -127, 0)]);
        assert_eq!(knob.poll_timeout(), Some(t + TILT_HOLD));
        assert_eq!(knob.handle_timeout(t + TILT_HOLD), vec![centred()]);
        assert_eq!(knob.key_up(KnobKey::Up, t + ms(100)), vec![]);
        assert_eq!(knob.poll_timeout(), None);
    }

    #[test]
    fn held_down_repeats_after_500_then_every_350_ms() {
        let t = Instant::now();
        let mut knob = KnobMapper::default();
        knob.key_down(KnobKey::Down, t);
        knob.handle_timeout(t + TILT_HOLD);
        // A platform key repeat changes nothing.
        assert_eq!(knob.key_down(KnobKey::Down, t + ms(300)), vec![]);
        assert_eq!(knob.poll_timeout(), Some(t + REPEAT_DELAY));
        assert_eq!(knob.handle_timeout(t + ms(500)), vec![state(0, 127, 0)]);
        assert_eq!(knob.handle_timeout(t + ms(580)), vec![centred()]);
        assert_eq!(knob.poll_timeout(), Some(t + ms(850)));
        assert_eq!(knob.handle_timeout(t + ms(850)), vec![state(0, 127, 0)]);
        knob.key_up(KnobKey::Down, t + ms(900));
        assert_eq!(knob.handle_timeout(t + ms(930)), vec![centred()]);
        assert_eq!(knob.poll_timeout(), None);
    }

    /// A caller that comes late (its loop was busy) gets one repeat, and the next 350 ms
    /// later, not every repeat it missed at once: those would turn the knob several detents
    /// in a burst.
    #[test]
    fn a_late_timeout_repeats_once() {
        let t = Instant::now();
        let mut knob = KnobMapper::default();
        knob.key_down(KnobKey::RotateRight, t);
        let late = t + ms(2000);
        assert_eq!(knob.handle_timeout(late), vec![state(0, 0, 1), centred()]);
        assert_eq!(knob.poll_timeout(), Some(late + REPEAT_INTERVAL));
        assert_eq!(knob.handle_timeout(late), vec![]);
    }

    #[test]
    fn left_and_right_rotate_by_default_and_tilt_in_the_tilt_layout() {
        let t = Instant::now();
        let mut knob = KnobMapper::default();
        assert_eq!(
            knob.key_down(KnobKey::Right, t),
            vec![state(0, 0, 1), centred()]
        );
        knob.key_up(KnobKey::Right, t + ms(50));
        assert_eq!(
            knob.key_down(KnobKey::RotateLeft, t + ms(60)),
            vec![state(0, 0, -1), centred()]
        );
        let mut knob = KnobMapper::new(KnobLayout::Tilt);
        assert_eq!(knob.key_down(KnobKey::Left, t), vec![state(-127, 0, 0)]);
        assert_eq!(
            knob.key_down(KnobKey::RotateRight, t + ms(10)),
            vec![state(-127, 0, 1), state(-127, 0, 0)]
        );
    }

    #[test]
    fn select_follows_the_key() {
        let t = Instant::now();
        let mut knob = KnobMapper::default();
        let down = KnobOutput::Report(KnobState {
            select: true,
            ..KnobState::default()
        });
        assert_eq!(knob.key_down(KnobKey::Select, t), vec![down]);
        assert_eq!(knob.key_down(KnobKey::Select, t + ms(30)), vec![]);
        assert_eq!(knob.key_up(KnobKey::Select, t + ms(400)), vec![centred()]);
    }

    #[test]
    fn short_back_is_back_and_long_back_is_the_host_screen() {
        let t = Instant::now();
        let mut knob = KnobMapper::default();
        assert_eq!(knob.key_down(KnobKey::Back, t), vec![]);
        let back = KnobOutput::Report(KnobState {
            back: true,
            ..KnobState::default()
        });
        assert_eq!(
            knob.key_up(KnobKey::Back, t + ms(200)),
            vec![back, centred()]
        );

        knob.key_down(KnobKey::Back, t + ms(1000));
        assert_eq!(knob.poll_timeout(), Some(t + ms(1800)));
        assert_eq!(
            knob.handle_timeout(t + ms(1800)),
            vec![KnobOutput::HostScreen]
        );
        assert_eq!(knob.key_up(KnobKey::Back, t + ms(2500)), vec![]);
    }

    #[test]
    fn home_is_a_press_and_a_release() {
        let mut knob = KnobMapper::default();
        let home = KnobOutput::Report(KnobState {
            home: true,
            ..KnobState::default()
        });
        assert_eq!(
            knob.key_down(KnobKey::Home, Instant::now()),
            vec![home, centred()]
        );
    }

    /// A platform's key repeat (a second down without an up) changes nothing, for every
    /// key: one of Home went to the phone as another Home, one of Back after the hold as a
    /// Back once let go, and one of a direction another key took over from as a new step.
    #[test]
    fn platform_repeats_are_ignored_for_every_key() {
        let t = Instant::now();
        let mut knob = KnobMapper::default();
        assert_eq!(knob.key_down(KnobKey::Home, t).len(), 2);
        assert_eq!(knob.key_down(KnobKey::Home, t + ms(30)), vec![]);
        knob.key_up(KnobKey::Home, t + ms(60));
        assert_eq!(knob.key_down(KnobKey::Home, t + ms(90)).len(), 2, "again");
        knob.key_up(KnobKey::Home, t + ms(120));

        let t = t + ms(1000);
        knob.key_down(KnobKey::Back, t);
        assert_eq!(knob.handle_timeout(t + BACK_HOLD), [KnobOutput::HostScreen]);
        assert_eq!(knob.key_down(KnobKey::Back, t + ms(830)), vec![]);
        assert_eq!(knob.poll_timeout(), None, "no second hold");
        assert_eq!(knob.key_up(KnobKey::Back, t + ms(900)), vec![], "no Back");

        let t = t + ms(1000);
        knob.key_down(KnobKey::Up, t);
        knob.key_down(KnobKey::Down, t + ms(10));
        assert_eq!(knob.key_down(KnobKey::Up, t + ms(20)), vec![]);
    }

    #[test]
    fn release_all_lets_go_of_held_select_and_tilt() {
        let t = Instant::now();
        let mut knob = KnobMapper::default();
        knob.key_down(KnobKey::Select, t);
        knob.key_down(KnobKey::Up, t);
        assert_eq!(knob.release_all(), vec![centred()]);
        assert_eq!(knob.poll_timeout(), None);
        assert_eq!(knob.release_all(), vec![]);
    }

    fn ms(n: u64) -> Duration {
        Duration::from_millis(n)
    }
}
