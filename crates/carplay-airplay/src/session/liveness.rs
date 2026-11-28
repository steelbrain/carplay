//! When the phone last sent anything, for the session watchdog.
//!
//! A phone can stop CarPlay, or leave the network, without closing its TCP connections. The
//! receiver only answers on the control channel and never writes to the screen stream, so
//! nothing would fail for a phone that stopped CarPlay (its TCP stack still answers the
//! control connection's keepalive probes), and only those probes would, after about 30 s, for
//! one that left the network: the session would stay open with its last picture on screen.
//! Instead a running session ends once the phone has sent nothing for
//! [`PHONE_SILENCE_LIMIT`], and one set up but not yet running (session SETUP, no RECORD)
//! after four times that: it holds the receiver's one session slot.

use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

/// How long a running session may go without anything from the phone. While a session runs
/// the phone sends `POST /feedback` every second and a screen keep-alive about every second,
/// so this much silence means it has gone.
pub(crate) const PHONE_SILENCE_LIMIT: Duration = Duration::from_secs(15);

/// The time anything last came from the phone, shared by the control connection and the
/// stream tasks of one session.
#[derive(Debug, Clone)]
pub(crate) struct Liveness {
    base: Instant,
    /// Milliseconds after `base`.
    last: Arc<AtomicU64>,
}

impl Liveness {
    /// Counts from `now`, as if the phone had just sent something.
    pub(crate) fn new(now: Instant) -> Self {
        Self {
            base: now,
            last: Arc::new(AtomicU64::new(0)),
        }
    }

    /// The phone sent something just now.
    pub(crate) fn heard(&self) {
        self.heard_at(Instant::now());
    }

    fn heard_at(&self, at: Instant) {
        let millis = at.saturating_duration_since(self.base).as_millis();
        self.last
            .fetch_max(u64::try_from(millis).unwrap_or(u64::MAX), Ordering::Relaxed);
    }

    /// How long the phone has sent nothing, at `now`.
    pub(crate) fn silent_for(&self, now: Instant) -> Duration {
        now.saturating_duration_since(self.base)
            .saturating_sub(Duration::from_millis(self.last.load(Ordering::Relaxed)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn silence_counts_from_the_last_thing_heard() {
        let start = Instant::now();
        let liveness = Liveness::new(start);
        assert_eq!(liveness.silent_for(start), Duration::ZERO);
        assert_eq!(
            liveness.silent_for(start + Duration::from_secs(4)),
            Duration::from_secs(4)
        );
        liveness.heard_at(start + Duration::from_secs(10));
        assert_eq!(
            liveness.silent_for(start + Duration::from_secs(12)),
            Duration::from_secs(2)
        );
        // A clone (a stream task's) shares it; an older report does not move it back.
        let stream = liveness.clone();
        stream.heard_at(start + Duration::from_secs(13));
        liveness.heard_at(start + Duration::from_secs(11));
        assert_eq!(
            liveness.silent_for(start + Duration::from_secs(13)),
            Duration::ZERO
        );
        // Asked about an earlier time: no silence, not an underflow.
        assert_eq!(liveness.silent_for(start), Duration::ZERO);
    }
}
