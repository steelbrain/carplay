//! How many control connections may hold no session at once, and how much is logged about
//! connections when they come in a flood.
//!
//! Anyone who reaches the control port may connect, and pair transiently with the fixed setup
//! code, so connections without a session are held to [`MAX_SESSIONLESS`]: when another one
//! comes, one of the others is dropped. The oldest that has not completed pair-verify against
//! a stored pairing goes first, from the newcomer's own address if there is one, so a flood
//! from one host drops its own connections before a phone that is still pairing; a connection
//! that verified against a stored pairing (the real phone, mid-handshake) goes only when every
//! other one did too. The connection holding the session is not counted.

use std::net::IpAddr;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use tokio::sync::Notify;
use tracing::{debug, info};

use super::SessionId;

/// Most control connections without a session at once.
pub(crate) const MAX_SESSIONLESS: usize = 8;
/// Lines about connections opened, closed, dropped or refused, and about requests anyone may
/// send, logged at their own level in [`LOG_INTERVAL`]; the rest go at debug and are summed
/// up at info once it is over.
const LOG_BURST: usize = 16;
/// See [`LOG_BURST`]; also how often the accept loop calls [`ConnectionLog::flush`].
pub(crate) const LOG_INTERVAL: Duration = Duration::from_secs(10);

/// The control connections that hold no session.
#[derive(Debug, Default)]
pub(crate) struct Sessionless {
    inner: Mutex<Vec<Connection>>,
    /// Lines about control connections.
    pub(crate) log: ConnectionLog,
}

/// Oldest first: connections are numbered as they are accepted.
#[derive(Debug)]
struct Connection {
    id: SessionId,
    /// The peer's address.
    ip: IpAddr,
    /// It completed pair-verify against a stored pairing.
    stored: bool,
    /// Told when it is dropped.
    dropped: Arc<Notify>,
}

/// A control connection's place among those that hold no session: counted while it is held,
/// given up when it is dropped (the connection sets up a session, or ends, a panic
/// included).
#[derive(Debug)]
pub(crate) struct Admission {
    sessionless: Arc<Sessionless>,
    id: SessionId,
    dropped: Arc<Notify>,
}

impl Admission {
    /// The connection completed pair-verify against a stored pairing.
    pub(crate) fn verified_stored(&self) {
        if let Some(connection) = self.sessionless.lock().iter_mut().find(|c| c.id == self.id) {
            connection.stored = true;
        }
    }

    /// Completes once the connection has been dropped to make room for another (at once if
    /// it was before this is awaited).
    pub(crate) async fn dropped(&self) {
        self.dropped.notified().await;
    }
}

impl Drop for Admission {
    fn drop(&mut self) {
        self.sessionless.lock().retain(|c| c.id != self.id);
    }
}

impl Sessionless {
    fn lock(&self) -> std::sync::MutexGuard<'_, Vec<Connection>> {
        self.inner.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Counts connection `id`, from `ip`, as holding no session (it was accepted, or its
    /// session ended) for as long as the [`Admission`] is held, and drops another one if
    /// there are more than [`MAX_SESSIONLESS`].
    pub(crate) fn admit(self: &Arc<Self>, id: SessionId, ip: IpAddr, stored: bool) -> Admission {
        // Made before the lock is taken, so that it is dropped after the lock is released
        // (its `Drop` takes the lock), also by a panic.
        let admission = Admission {
            sessionless: self.clone(),
            id,
            dropped: Arc::new(Notify::new()),
        };
        let mut connections = self.lock();
        let at = connections.partition_point(|c| c.id < id);
        connections.insert(
            at,
            Connection {
                id,
                ip,
                stored,
                dropped: admission.dropped.clone(),
            },
        );
        if connections.len() <= MAX_SESSIONLESS {
            return admission;
        }
        // Never the one just counted.
        let others = || connections.iter().filter(|c| c.id != id);
        let Some(victim) = others()
            .find(|c| !c.stored && c.ip == ip)
            .or_else(|| others().find(|c| !c.stored))
            .or_else(|| others().next())
            .map(|c| c.id)
        else {
            return admission;
        };
        let Some(at) = connections.iter().position(|c| c.id == victim) else {
            return admission;
        };
        let dropped = connections.remove(at);
        // Kept until it is awaited: the connection may be busy, writing a reply.
        dropped.dropped.notify_one();
        let (session, peer, stored) = (dropped.id.0, dropped.ip, dropped.stored);
        if self.log.loud(Line::Dropped) {
            info!(
                session,
                %peer,
                stored_pairing = stored,
                "dropped the oldest control connection without a session: more than \
                 {MAX_SESSIONLESS}"
            );
        } else {
            debug!(session, %peer, stored_pairing = stored, "dropped a control connection");
        }
        admission
    }

    #[cfg(test)]
    fn ids(&self) -> Vec<u64> {
        self.lock().iter().map(|c| c.id.0).collect()
    }
}

/// A kind of line about a control connection.
#[derive(Debug, Clone, Copy)]
pub(crate) enum Line {
    Opened = 0,
    Closed = 1,
    Dropped = 2,
    /// Closed at once: to an address not served (`Receiver::with_accept_filter`).
    Refused = 3,
    /// About a request anyone may send without end, refused or answered: before pairing,
    /// pairing and MFi-SAP themselves, a SETUP without a stored pairing or while another
    /// session runs, a TEARDOWN or a phone command without a session.
    Request = 4,
}

/// Holds lines about control connections and the requests anyone may send on them to
/// [`LOG_BURST`] at their own level (info or warn) in [`LOG_INTERVAL`], so a flood of either
/// does not flood the log. A phone's own lines, a few, stay at their level.
#[derive(Debug, Default)]
pub(crate) struct ConnectionLog {
    window: Mutex<Window>,
}

#[derive(Debug, Default, PartialEq, Eq)]
struct Window {
    /// When the first line of this interval came.
    start: Option<Instant>,
    /// Lines logged at their own level in it.
    loud: usize,
    /// Lines held back to debug, by [`Line`].
    quiet: [u64; 5],
}

impl ConnectionLog {
    /// Whether a line of `kind` goes at its own level now; if not, it goes at debug and is
    /// counted.
    pub(crate) fn loud(&self, kind: Line) -> bool {
        self.loud_at(kind, Instant::now())
    }

    /// Sums up the lines held back once their interval is over, so none is lost when the
    /// connections stop coming.
    pub(crate) fn flush(&self) {
        self.flush_at(Instant::now());
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Window> {
        self.window.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn loud_at(&self, kind: Line, now: Instant) -> bool {
        let mut window = self.lock();
        window.roll(now);
        window.start.get_or_insert(now);
        if window.loud < LOG_BURST {
            window.loud += 1;
            true
        } else {
            window.quiet[kind as usize] += 1;
            false
        }
    }

    /// The counts summed up, if the interval was over and lines were held back.
    fn flush_at(&self, now: Instant) -> Option<[u64; 5]> {
        self.lock().roll(now)
    }

    /// The lines held back in this interval, by [`Line`].
    #[cfg(test)]
    pub(crate) fn held_back(&self) -> [u64; 5] {
        self.lock().quiet
    }
}

impl Window {
    /// Ends the interval if it is over, summing up the lines held back in it.
    fn roll(&mut self, now: Instant) -> Option<[u64; 5]> {
        let start = self.start?;
        let elapsed = now.saturating_duration_since(start);
        if elapsed < LOG_INTERVAL {
            return None;
        }
        let quiet = std::mem::take(self).quiet;
        let [opened, closed, dropped, refused, requests] = quiet;
        if quiet.iter().sum::<u64>() == 0 {
            return None;
        }
        info!(
            opened,
            closed,
            dropped,
            refused,
            requests,
            "more lines about control connections in the last {:.0} s, logged at debug only",
            elapsed.as_secs_f32()
        );
        Some(quiet)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const HERE: IpAddr = IpAddr::V4(std::net::Ipv4Addr::LOCALHOST);
    const THERE: IpAddr = IpAddr::V4(std::net::Ipv4Addr::new(192, 0, 2, 7));

    fn admit(sessionless: &Arc<Sessionless>, id: u64, ip: IpAddr, stored: bool) -> Admission {
        sessionless.admit(SessionId(id), ip, stored)
    }

    /// Whether the connection was told it is dropped (taking the news).
    fn dropped(admission: &Admission) -> bool {
        let mut dropped = std::pin::pin!(admission.dropped());
        let mut cx = std::task::Context::from_waker(std::task::Waker::noop());
        dropped.as_mut().poll(&mut cx).is_ready()
    }

    #[test]
    fn the_oldest_without_a_stored_pairing_makes_room() {
        let sessionless = Arc::new(Sessionless::default());
        let mut admitted: Vec<_> = (1..=8)
            .map(|id| admit(&sessionless, id, HERE, false))
            .collect();
        admitted[0].verified_stored();
        assert!(admitted.iter().all(|a| !dropped(a)), "eight fit");
        // The ninth drops the oldest that did not verify against a stored pairing: 2.
        admitted.push(admit(&sessionless, 9, HERE, false));
        assert!(dropped(&admitted[1]));
        assert!(admitted.iter().all(|a| !dropped(a)));
        assert_eq!(sessionless.ids(), [1, 3, 4, 5, 6, 7, 8, 9]);
        // A connection with a session gives its admission up; once its session ends, it is
        // admitted again.
        drop(admitted.remove(2));
        admitted.push(admit(&sessionless, 10, HERE, false));
        assert!(admitted.iter().all(|a| !dropped(a)));
        admitted.push(admit(&sessionless, 3, HERE, false));
        assert!(
            dropped(&admitted[2]),
            "4, the oldest unverified but 3 itself"
        );
        assert_eq!(sessionless.ids(), [1, 3, 5, 6, 7, 8, 9, 10]);
        // A dropped connection that ends gives up nothing the others hold.
        drop(admitted.remove(1));
        assert_eq!(sessionless.ids(), [1, 3, 5, 6, 7, 8, 9, 10]);
        drop(admitted);
        assert_eq!(sessionless.ids(), [0u64; 0]);
    }

    #[test]
    fn verified_connections_are_dropped_only_when_all_are() {
        let sessionless = Arc::new(Sessionless::default());
        let mut admitted: Vec<_> = (1..=8)
            .map(|id| admit(&sessionless, id, HERE, true))
            .collect();
        admitted.push(admit(&sessionless, 9, HERE, false));
        assert!(dropped(&admitted[0]), "all verified: the oldest");
        assert!(admitted.iter().all(|a| !dropped(a)));
        admitted.push(admit(&sessionless, 10, HERE, false));
        assert!(dropped(&admitted[8]), "9, not a verified one");
        assert_eq!(sessionless.ids(), [2, 3, 4, 5, 6, 7, 8, 10]);
    }

    #[test]
    fn a_flood_from_one_address_drops_its_own_first() {
        let sessionless = Arc::new(Sessionless::default());
        // A phone from elsewhere, still pairing, then a flood from here.
        let phone = admit(&sessionless, 1, THERE, false);
        let flood: Vec<_> = (2..=20)
            .map(|id| admit(&sessionless, id, HERE, false))
            .collect();
        assert!(!dropped(&phone), "the flood dropped its own");
        assert!(flood[..12].iter().all(dropped));
        assert_eq!(sessionless.ids(), [1, 14, 15, 16, 17, 18, 19, 20]);
        // From an address with none of the others, the oldest unverified overall.
        let _other = admit(
            &sessionless,
            21,
            IpAddr::V4(std::net::Ipv4Addr::new(192, 0, 2, 8)),
            false,
        );
        assert!(dropped(&phone));
    }

    #[test]
    fn lines_past_the_burst_are_held_back_and_summed_up() {
        let log = ConnectionLog::default();
        let start = Instant::now();
        let at = |ms| start + Duration::from_millis(ms);
        for i in 0..LOG_BURST {
            assert!(log.loud_at(Line::Opened, at(u64::try_from(i).unwrap())));
        }
        assert!(!log.loud_at(Line::Opened, at(100)));
        assert!(!log.loud_at(Line::Dropped, at(200)));
        assert!(!log.loud_at(Line::Closed, at(300)));
        assert!(!log.loud_at(Line::Refused, at(400)));
        assert!(!log.loud_at(Line::Refused, at(500)));
        assert!(!log.loud_at(Line::Request, at(600)));
        assert_eq!(log.flush_at(at(9_999)), None, "the interval goes on");
        // Summed up when it is over, though nothing else comes.
        assert_eq!(log.flush_at(at(10_000)), Some([1, 1, 1, 2, 1]));
        assert_eq!(*log.lock(), Window::default());
        assert!(log.loud_at(Line::Opened, at(10_001)));
        // An interval with nothing held back sums up nothing.
        assert_eq!(log.flush_at(at(30_000)), None);
    }
}
