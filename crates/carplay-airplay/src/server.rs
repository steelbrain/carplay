//! The receiver's listener: accepts control connections and runs a session for each.

use std::collections::HashSet;
use std::net::SocketAddr;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use carplay_hap::{AccessoryIdentity, PairingStore};
use carplay_mfi::Coprocessor;
use tokio::net::TcpListener;
use tokio::sync::mpsc;
use tracing::{debug, info, warn};

use crate::info::ReceiverInfo;
use crate::net;
use crate::pairing::PairingWindow;
use crate::playback::PlaybackClock;
use crate::session::{
    LOG_INTERVAL, Line, PHONE_SILENCE_LIMIT, SETUP_DEADLINE, SessionEvent, SessionId, Sessionless,
    run_control_connection,
};

/// Everything a receiver needs.
#[derive(Debug, Clone)]
pub struct ReceiverServices {
    /// What to advertise.
    pub info: ReceiverInfo,
    /// Long-term pairing identity (its pairing ID must equal `info.pairing_id`).
    pub identity: Arc<AccessoryIdentity>,
    /// Paired phones.
    pub store: Arc<dyn PairingStore>,
    /// MFi coprocessor for `/auth-setup`.
    pub coprocessor: Arc<dyn Coprocessor>,
    /// While phones that are not in `store` may pair: the application opens and closes it.
    pub pairing: PairingWindow,
}

/// State shared by every connection.
#[derive(Debug)]
pub(crate) struct Context {
    pub(crate) info: ReceiverInfo,
    pub(crate) identity: Arc<AccessoryIdentity>,
    pub(crate) store: Arc<dyn PairingStore>,
    pub(crate) coprocessor: Arc<dyn Coprocessor>,
    pub(crate) pairing: PairingWindow,
    /// The controllers whose repeated pair-setup has been logged, once each (see
    /// `Control::pair_setup`). Only stored controllers get in, and only the pairing window
    /// stores new ones.
    pub(crate) pairing_again_logged: Mutex<HashSet<Vec<u8>>>,
    pub(crate) events: mpsc::UnboundedSender<SessionEvent>,
    pub(crate) active_session: Mutex<Option<SessionId>>,
    /// The control connections that hold no session.
    pub(crate) sessionless: Arc<Sessionless>,
    /// What each audio stream is playing, for `POST /feedback`.
    pub(crate) playback: Arc<PlaybackClock>,
    /// The base of `timestampRawNs` in `/feedback` replies.
    pub(crate) started: Instant,
}

impl Context {
    pub(crate) fn emit(&self, event: SessionEvent) {
        // The application dropping its receiver just means nobody is listening anymore.
        let _ = self.events.send(event);
    }
}

/// Decides from a connection's local address (the address the phone dialed) whether to
/// serve it.
#[derive(Clone)]
struct AcceptFilter(Arc<dyn Fn(SocketAddr) -> bool + Send + Sync>);

impl std::fmt::Debug for AcceptFilter {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("AcceptFilter")
    }
}

/// A bound receiver, ready to serve.
#[derive(Debug)]
pub struct Receiver {
    listener: TcpListener,
    ctx: Arc<Context>,
    next_id: AtomicU64,
    accept: Option<AcceptFilter>,
    silence_limit: Duration,
    setup_deadline: Duration,
}

impl Receiver {
    /// Binds the control port on every interface (dual-stack; `0` picks a free port) and
    /// returns the receiver with the channel its events arrive on.
    pub fn bind(
        services: ReceiverServices,
        port: u16,
    ) -> std::io::Result<(Self, mpsc::UnboundedReceiver<SessionEvent>)> {
        Self::bind_on(services, port, None)
    }

    /// Like [`Receiver::bind`], but with `interface` set accepts phones only on that
    /// interface (Linux, needs `CAP_NET_RAW`): a head unit serves its own access point, not
    /// whatever other network the machine is on.
    pub fn bind_on(
        services: ReceiverServices,
        port: u16,
        interface: Option<&str>,
    ) -> std::io::Result<(Self, mpsc::UnboundedReceiver<SessionEvent>)> {
        let listener = net::listen_dual_stack(port, interface)?;
        let (events, events_rx) = mpsc::unbounded_channel();
        let ctx = Arc::new(Context {
            info: services.info,
            identity: services.identity,
            store: services.store,
            coprocessor: services.coprocessor,
            pairing: services.pairing,
            pairing_again_logged: Mutex::default(),
            events,
            active_session: Mutex::new(None),
            sessionless: Arc::default(),
            playback: Arc::new(PlaybackClock::default()),
            started: Instant::now(),
        });
        Ok((
            Self {
                listener,
                ctx,
                next_id: AtomicU64::new(1),
                accept: None,
                silence_limit: PHONE_SILENCE_LIMIT,
                setup_deadline: SETUP_DEADLINE,
            },
            events_rx,
        ))
    }

    /// Serves only connections whose local address passes `filter` (IPv4-mapped addresses
    /// are given as plain IPv4); others are closed at once. For hosts that cannot bind to an
    /// interface (`SO_BINDTODEVICE` needs privileges an Android app does not have): listen on
    /// every interface, then accept only the access point's own addresses.
    #[must_use]
    pub fn with_accept_filter(
        mut self,
        filter: impl Fn(SocketAddr) -> bool + Send + Sync + 'static,
    ) -> Self {
        self.accept = Some(AcceptFilter(Arc::new(filter)));
        self
    }

    /// Ends a running session (after RECORD) once the phone has sent nothing for `limit`,
    /// instead of the default 15 s, and a session set up but not yet running after four
    /// times that: a phone can stop CarPlay or leave the network without closing its
    /// connections. For tests.
    #[must_use]
    pub fn with_silence_limit(mut self, limit: Duration) -> Self {
        self.silence_limit = limit;
        self
    }

    /// Closes a control connection that has not set up a session `deadline` after it was
    /// accepted, instead of the default 60 s. For tests.
    #[must_use]
    pub fn with_setup_deadline(mut self, deadline: Duration) -> Self {
        self.setup_deadline = deadline;
        self
    }

    /// Where the receiver records what each audio stream is playing: the platform's audio
    /// output fills it, and the phone is told in its `POST /feedback` (see
    /// [`crate::playback`]).
    pub fn playback_clock(&self) -> Arc<PlaybackClock> {
        self.ctx.playback.clone()
    }

    /// The bound address.
    pub fn local_addr(&self) -> std::io::Result<SocketAddr> {
        self.listener.local_addr()
    }

    /// Accepts connections until the task is dropped.
    pub async fn serve(self) {
        info!(addr = ?self.listener.local_addr().ok(), "CarPlay receiver listening");
        let mut flush = tokio::time::interval(LOG_INTERVAL);
        flush.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        loop {
            let accepted = tokio::select! {
                accepted = self.listener.accept() => accepted,
                _ = flush.tick() => {
                    // What a flood of connections held back is summed up once it is over,
                    // though nothing comes after it.
                    self.ctx.sessionless.log.flush();
                    continue;
                }
            };
            match accepted {
                Ok((stream, peer)) => {
                    if let Some(AcceptFilter(filter)) = &self.accept {
                        let local = stream.local_addr().map(net::canonical);
                        if !local.as_ref().is_ok_and(|local| filter(*local)) {
                            // Anyone on another network may send these without end.
                            if self.ctx.sessionless.log.loud(Line::Refused) {
                                warn!(%peer, ?local, "refused a connection to an address not served");
                            } else {
                                debug!(%peer, ?local, "refused a connection to an address not served");
                            }
                            continue;
                        }
                    }
                    let id = SessionId(self.next_id.fetch_add(1, Ordering::Relaxed));
                    // Counted here, in the order connections are accepted, so the oldest is
                    // the one dropped to make room.
                    let admission =
                        self.ctx
                            .sessionless
                            .admit(id, net::canonical(peer).ip(), false);
                    tokio::spawn(run_control_connection(
                        stream,
                        id,
                        self.ctx.clone(),
                        admission,
                        self.silence_limit,
                        self.setup_deadline,
                    ));
                }
                Err(err) => {
                    // Typically EMFILE; back off briefly rather than spinning.
                    warn!(%err, "accept failed");
                    tokio::time::sleep(Duration::from_millis(100)).await;
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::info::{DisplayInfo, SOURCE_VERSION, default_audio_formats};
    use carplay_hap::MemoryPairingStore;
    use tokio::io::AsyncReadExt as _;

    fn services() -> ReceiverServices {
        let identity = Arc::new(AccessoryIdentity::new("ID", [7u8; 32]));
        ReceiverServices {
            info: ReceiverInfo {
                device_id: "02:00:00:00:00:01".parse().unwrap(),
                pairing_id: identity.pairing_id().to_owned(),
                public_key: identity.public_key().to_bytes(),
                name: "Car".into(),
                model: "Model".into(),
                manufacturer: "Maker".into(),
                source_version: SOURCE_VERSION.into(),
                firmware_revision: "0".into(),
                bluetooth_address: None,
                display: DisplayInfo {
                    uuid: "e5f7a68d-7b0f-4305-984b-974f677a150b".into(),
                    width_pixels: 800,
                    height_pixels: 480,
                    width_mm: 127,
                    height_mm: 76,
                    max_fps: 60,
                    input: crate::info::InputMode::default(),
                },
                audio_formats: default_audio_formats(),
                night_mode: false,
                right_hand_drive: false,
                oem_app: None,
            },
            identity,
            store: Arc::new(MemoryPairingStore::new()),
            coprocessor: Arc::new(carplay_mfi::testing::coprocessor()),
            pairing: PairingWindow::default(),
        }
    }

    #[tokio::test]
    async fn accept_filter_closes_connections_to_other_addresses() {
        let (receiver, mut events) = Receiver::bind(services(), 0).unwrap();
        let port = receiver.local_addr().unwrap().port();
        let receiver = receiver.with_accept_filter(|local| !local.ip().is_loopback());
        let server = tokio::spawn(receiver.serve());
        let mut client = tokio::net::TcpStream::connect(("127.0.0.1", port))
            .await
            .unwrap();
        let mut buf = [0u8; 1];
        let read = tokio::time::timeout(Duration::from_secs(5), client.read(&mut buf))
            .await
            .expect("closed promptly");
        assert!(matches!(read, Ok(0) | Err(_)), "connection was closed");
        assert!(events.try_recv().is_err(), "no session started");
        server.abort();
    }

    /// Anyone on another network may open connections without end: past a few, the lines
    /// about refusing them go at debug and are summed up.
    #[tokio::test]
    async fn refused_connections_are_logged_like_the_others() {
        let (receiver, _events) = Receiver::bind(services(), 0).unwrap();
        let port = receiver.local_addr().unwrap().port();
        let receiver = receiver.with_accept_filter(|local| !local.ip().is_loopback());
        let ctx = receiver.ctx.clone();
        let server = tokio::spawn(receiver.serve());
        for _ in 0..20 {
            let mut client = tokio::net::TcpStream::connect(("127.0.0.1", port))
                .await
                .unwrap();
            let mut buf = [0u8; 1];
            let read = tokio::time::timeout(Duration::from_secs(5), client.read(&mut buf)).await;
            assert!(matches!(read, Ok(Ok(0) | Err(_))), "connection was closed");
        }
        assert_eq!(ctx.sessionless.log.held_back(), [0, 0, 0, 4, 0]);
        server.abort();
    }

    #[tokio::test]
    async fn accept_filter_serves_allowed_addresses() {
        let (receiver, mut events) = Receiver::bind(services(), 0).unwrap();
        let port = receiver.local_addr().unwrap().port();
        let receiver = receiver.with_accept_filter(|local| local.ip().is_loopback());
        let server = tokio::spawn(receiver.serve());
        let _client = tokio::net::TcpStream::connect(("127.0.0.1", port))
            .await
            .unwrap();
        let event = tokio::time::timeout(Duration::from_secs(5), events.recv())
            .await
            .expect("an event")
            .expect("open channel");
        assert!(matches!(event, SessionEvent::Started { .. }));
        server.abort();
    }
}
