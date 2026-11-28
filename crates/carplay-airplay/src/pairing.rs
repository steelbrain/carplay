//! Whether an iPhone this receiver has no pairing for may pair: the application's pairing
//! window, as the control connections see it.
//!
//! Anyone who reaches the control port may run pair-setup: the setup code is the fixed
//! `3939`. So a controller that has not paired before is stored only while the window is
//! open; one that has may pair again at any time (an iPhone runs pair-setup on every
//! connection), and only a pairing that is stored gives a session.

use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use tracing::info;

/// How long after the application closes its pairing window an iPhone that has not paired
/// before may still pair. The window closes while such a phone is on its way: on Linux when
/// the phone's control connection opens, before its pair-setup; on Android when the phone
/// has identified itself over Bluetooth, before it joins the network. A phone opens the
/// session 1 to 5 s after it is asked to (the Android receiver waits 20 s for it); 60 s is
/// what the Linux receiver keeps Bluetooth pairing open for after a phone pairs, for the move
/// to Wi-Fi.
pub const PAIRING_GRACE: Duration = Duration::from_secs(60);

/// Whether an iPhone this receiver has no pairing for may pair now: while the application's
/// pairing window is open, and for [`PAIRING_GRACE`] after it closes. Cheap to clone; the
/// clones are one window. Starts closed.
#[derive(Debug, Clone, Default)]
pub struct PairingWindow(Arc<Mutex<Window>>);

#[derive(Debug, Default)]
struct Window {
    /// The application's window is open.
    open: bool,
    /// Open until then besides: the grace after the application's window closed, or
    /// [`PairingWindow::open_for`].
    until: Option<Instant>,
}

impl Window {
    /// Open until `how_long` from `now` at least.
    fn open_for(&mut self, how_long: Duration, now: Instant) {
        self.until = self.until.max(now.checked_add(how_long));
    }
}

impl PairingWindow {
    /// A window, open or not. Open, it stays so until [`PairingWindow::set_open`] closes it.
    pub fn new(open: bool) -> Self {
        let window = Self::default();
        window.lock().open = open;
        window
    }

    /// Opens or closes the window. Closed, new iPhones may still pair for
    /// [`PAIRING_GRACE`].
    pub fn set_open(&self, open: bool) {
        if self.set_open_at(open, Instant::now()) {
            if open {
                info!("pairing is open: iPhones that have not paired before may pair");
            } else {
                info!(
                    "pairing closed: iPhones that have not paired before may still pair for \
                     {} s",
                    PAIRING_GRACE.as_secs()
                );
            }
        }
    }

    /// Lets new iPhones pair for `how_long` from now, whatever the application's window
    /// does, unless they may for longer already.
    pub fn open_for(&self, how_long: Duration) {
        self.open_for_at(how_long, Instant::now());
        info!(
            "iPhones that have not paired before may pair for {} s",
            how_long.as_secs()
        );
    }

    /// Whether an iPhone that has not paired before may pair now.
    pub fn is_open(&self) -> bool {
        self.is_open_at(Instant::now())
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Window> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// [`PairingWindow::set_open`] at `now`; whether that changed it.
    fn set_open_at(&self, open: bool, now: Instant) -> bool {
        let mut window = self.lock();
        if window.open == open {
            return false;
        }
        window.open = open;
        if !open {
            window.open_for(PAIRING_GRACE, now);
        }
        true
    }

    fn open_for_at(&self, how_long: Duration, now: Instant) {
        self.lock().open_for(how_long, now);
    }

    fn is_open_at(&self, now: Instant) -> bool {
        let window = self.lock();
        window.open || window.until.is_some_and(|until| now < until)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Closed from the start; open while the application's window is, and for the grace
    /// after it closes; closing it again does not start the grace over.
    #[test]
    fn the_window_stays_open_for_the_grace_after_it_closes() {
        let start = Instant::now();
        let at = |secs| start + Duration::from_secs(secs);
        let window = PairingWindow::default();
        assert!(!window.is_open_at(start));
        assert!(!window.set_open_at(false, start), "closed already");
        assert!(!window.is_open_at(at(1)), "no grace without a window");

        assert!(window.set_open_at(true, at(10)));
        assert!(
            window.clone().is_open_at(at(500)),
            "a clone is the same window"
        );
        assert!(window.set_open_at(false, at(600)));
        assert!(window.is_open_at(at(600)));
        assert!(window.is_open_at(at(659)));
        assert!(!window.set_open_at(false, at(650)));
        assert!(!window.is_open_at(at(660)));
        assert!(!window.is_open_at(at(10_000)));

        assert!(PairingWindow::new(true).is_open_at(at(10_000)));
    }

    /// Opened for a while, the window closes after it, and a shorter opening meanwhile does
    /// not shorten it.
    #[test]
    fn a_window_opened_for_a_while_closes_after_it() {
        let start = Instant::now();
        let at = |secs| start + Duration::from_secs(secs);
        let window = PairingWindow::default();
        window.open_for_at(Duration::from_secs(60), at(0));
        window.open_for_at(Duration::from_secs(10), at(5));
        assert!(window.is_open_at(at(59)));
        assert!(!window.is_open_at(at(60)));
        // The application's window opening and closing meanwhile leaves it as long.
        window.open_for_at(Duration::from_secs(60), at(100));
        assert!(window.set_open_at(true, at(101)));
        assert!(window.set_open_at(false, at(102)));
        assert!(window.is_open_at(at(161)));
        assert!(!window.is_open_at(at(162)));
    }
}
