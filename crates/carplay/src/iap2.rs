//! Runs the iAP2 accessory on a transport: a Bluetooth RFCOMM connection before the phone
//! joins Wi-Fi, or the CarPlay session's tunnel after.

use std::collections::BTreeMap;
use std::net::IpAddr;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use anyhow::{Context as _, Result, bail};
use bytes::{Bytes, BytesMut};
use carplay_airplay::info::ReceiverInfo;
use carplay_airplay::session::SessionHandle;
use carplay_iap2::accessory::{
    Accessory, AccessoryConfig, AccessoryEvent, AuthenticationState, DeviceWifiOutcome,
    DeviceWifiRequest, IdentificationState, LinkProfile, StartSessionInfo, WifiCredentials,
};
use carplay_iap2::shared_network::{ConnectionWatch, Origin, SharedNetworkError};
use carplay_mfi::Coprocessor;
use tokio::sync::{mpsc, watch};
use tracing::{debug, info, warn};

use crate::state::State;
use carplay_metadata::metadata::Metadata;
use carplay_metadata::reported::{self, Reported};

/// How long the phone gets to open the CarPlay session after being asked over Bluetooth.
/// It normally takes 1 to 5 s. iOS sometimes joins the Wi-Fi network and then never
/// connects (seen after the receiver restarted under a running session); asking again on
/// a fresh Bluetooth connection gets it going.
const START_SESSION_WAIT: Duration = Duration::from_secs(20);

/// How long the phone gets, once the iAP2 link over Bluetooth is up, to accept
/// identification and finish authentication. Both normally take under a second
/// (about 0.65 s from the link to 0xAA05), and a packet lost on
/// the link costs a retransmission timeout of 1.5 to 2 s. Real iPhones have instead stalled
/// right after 0xAA00 on reconnects, which left the link open with nothing to end it;
/// dropping it gets the phone going on the next connection. The phone's prompts are not
/// inside it: the one for sharing its Wi-Fi network follows 0x5700, which goes out once
/// both are through, or sooner only if the phone asks for the network (0x5702) or the
/// endpoint (0x4300) before then, which real iPhones have not been seen to do (6.1). It runs
/// from the link first coming up: a link the phone resets and brings up again before then
/// does not get it afresh, so a phone that keeps doing that is given up on as well.
const BOOTSTRAP_WAIT: Duration = Duration::from_secs(15);

/// How long one write to the phone may wait. An RFCOMM write waits while the phone takes
/// nothing (it grants no credits), and while it waits none of the timers here run: not the
/// link's retransmissions, nor the bootstrap and start-session waits. The link layer gives
/// up on a phone that acknowledges nothing once its retransmissions are spent, after about
/// 9 s when the phone keeps the timers this accessory proposes (1.5 s, 5 retransmissions);
/// a phone that takes nothing for longer is given up on the same way. Writes into the
/// CarPlay session's tunnel are queued and never wait. (The Android app's writes never
/// wait either: its own thread writes the socket.)
const WRITE_WAIT: Duration = Duration::from_secs(10);

/// Transport label in logs.
const BLUETOOTH: &str = "Bluetooth";

/// The home-screen finding while a Bluetooth link has no network to send the phone to
/// ([`no_network_finding`]).
pub const NO_NETWORK_FINDING: &str = "shared-network-not-shared";

/// The finding for [`Iap2Setup::without_network`]: on a shared network, the phone was
/// asked for its Wi-Fi network (0x5700) and did not name one that can be used, and this
/// computer knows no network either, so 0x5702 and 0x4300 stay unanswered. `None` while no
/// link waits like that. It follows the latest link and what its phone answered last.
pub fn no_network_finding(waiting: &BTreeMap<u64, NoNetwork>) -> Option<carplay_ui::Finding> {
    let latest = waiting.values().next_back()?;
    let (title, detail) = match &latest.outcome {
        // It shared its network, which cannot be used (`SharedNetworkError`: open, WEP, a
        // name iAP2 cannot carry, ...), so allowing it again changes nothing. The details
        // say which, and what to change.
        DeviceWifiOutcome::Answered { ssid, .. } => (
            carplay_ui::Text::message("finding.shared-network-not-shared.title-unusable"),
            carplay_ui::Message::new("finding.shared-network-not-shared.detail-unusable")
                .with("network", ssid.clone())
                .into(),
        ),
        // The Wi-Fi network's name is what is missing (`SharedNetworkError::NoSsid`; the
        // finding is raised only when nothing can be handed over). Each new Bluetooth link
        // asks again (`Iap2Setup::link_config`; a refusal is not remembered), and iOS asks
        // its user before it answers. Bluetooth turned off
        // on the iPhone ends the link (and the finding with it); turned on again, the
        // iPhone reconnects, or the receiver calls it within `RECONNECT_INTERVAL` (app.rs),
        // and the new link asks. "CarPlay's settings file" is the term the other findings
        // use.
        DeviceWifiOutcome::Declined
        | DeviceWifiOutcome::Unavailable
        | DeviceWifiOutcome::TimedOut => (
            carplay_ui::Text::message("finding.shared-network-not-shared.title"),
            carplay_ui::Text::message("finding.shared-network-not-shared.detail"),
        ),
    };
    Some(carplay_ui::Finding {
        id: NO_NETWORK_FINDING.to_owned(),
        title,
        detail,
        fixable: false,
        technical: no_network_reason(&latest.outcome, &latest.error),
    })
}

/// Why one Bluetooth link has no network to send the phone to ([`no_network_finding`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NoNetwork {
    /// What the phone answered last when asked for its network.
    outcome: DeviceWifiOutcome,
    /// Why no network is left to hand over.
    error: SharedNetworkError,
}

/// Everything an accessory needs; shared by every connection.
#[derive(Debug)]
pub struct Iap2Setup {
    config: AccessoryConfig,
    coprocessor: Arc<dyn Coprocessor>,
    state: Arc<State>,
    /// Number of CarPlay sessions the phone has opened so far.
    sessions: watch::Receiver<u64>,
    /// [`START_SESSION_WAIT`], shorter in tests.
    start_session_wait: Duration,
    /// [`BOOTSTRAP_WAIT`], shorter in tests.
    bootstrap_wait: Duration,
    /// [`WRITE_WAIT`], shorter in tests.
    write_wait: Duration,
    /// Where what the phone reports goes.
    metadata: Option<Metadata>,
    /// Now Playing, route guidance, calls and the rest, merged across updates and links.
    reported: Mutex<Reported>,
    /// On a shared network: watches for the phone's connection after 0x4301, and where
    /// to send the message when it does not come.
    no_connection: Option<(ConnectionWatch, mpsc::UnboundedSender<String>)>,
    /// Where the phone is sent: `config` has it as it was at the start; on a shared network
    /// it follows the host's network ([`Iap2Setup::set_access_point`]).
    access_point: watch::Sender<AccessPoint>,
    /// On a shared network: the Bluetooth links left with no network to send the phone to
    /// after asking it, by link, with why ([`no_network_finding`]).
    without_network: watch::Sender<BTreeMap<u64, NoNetwork>>,
    /// Numbers the links for `without_network`.
    links: AtomicU64,
}

/// How an iAP2 connection over Bluetooth ended without an error.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Ended {
    /// The phone closed it.
    Closed,
    /// The phone was asked to start CarPlay and did not within [`START_SESSION_WAIT`]; the
    /// caller should drop the Bluetooth link so the next connection asks again.
    StartIgnored,
    /// The phone did not accept identification and authentication within
    /// [`BOOTSTRAP_WAIT`] of the link first coming up; the caller should drop the Bluetooth
    /// link so the next connection starts over.
    BootstrapStalled,
    /// The receiver's addresses changed after the phone was sent to the old ones (0x4301)
    /// and before it connected; the caller should drop the Bluetooth link so the next
    /// connection sends it to the new ones.
    Readdressed,
}

/// The access point, as the accessory hands it to the phone: the receiver's own, or on a
/// shared network the host's.
#[derive(Debug, Clone)]
pub struct AccessPoint {
    /// The network handed over in 0x5703 and 0x4301; `None` while only the phone can name
    /// it (`ask`).
    pub wifi: Option<WifiCredentials>,
    /// The receiver's addresses on it.
    pub addresses: Vec<IpAddr>,
    /// On a shared network whose name or password the host lacks: ask the phone for its
    /// network first (0x5700). Its answer is remembered in the state.
    pub ask: Option<DeviceWifiRequest>,
}

impl Iap2Setup {
    /// Builds the accessory configuration from what the receiver advertises. `sessions`
    /// counts the CarPlay sessions the phone opens.
    pub fn new(
        info: &ReceiverInfo,
        bluetooth_address: [u8; 6],
        access_point: AccessPoint,
        control_port: u16,
        coprocessor: Arc<dyn Coprocessor>,
        state: Arc<State>,
        sessions: watch::Receiver<u64>,
    ) -> Result<Self> {
        let mut config = AccessoryConfig::new(
            info.name.clone(),
            info.model.clone(),
            info.manufacturer.clone(),
            // Any stable string works as the serial number; the Wi-Fi MAC is unique per box.
            info.device_id.to_string(),
            bluetooth_address,
        );
        config.wifi.clone_from(&access_point.wifi);
        config.ask_device_for_wifi.clone_from(&access_point.ask);
        config.start_session = Some(StartSessionInfo {
            ip_addresses: access_point.addresses.clone(),
            port: control_port,
            device_id: info.device_id.to_string(),
            public_key: info.public_key.to_vec(),
            source_version: info.source_version.clone(),
            sdk_version: None,
            supports_mutual_authentication: None,
        });
        config.validate().context("iAP2 accessory configuration")?;
        Ok(Self {
            config,
            coprocessor,
            state,
            sessions,
            start_session_wait: START_SESSION_WAIT,
            bootstrap_wait: BOOTSTRAP_WAIT,
            write_wait: WRITE_WAIT,
            metadata: None,
            reported: Mutex::default(),
            no_connection: None,
            without_network: watch::channel(BTreeMap::new()).0,
            links: AtomicU64::new(0),
            access_point: watch::channel(access_point).0,
        })
    }

    /// On a shared network: the host's network is at other addresses or on another channel
    /// now (`Shared::follow`). Each new link hands the phone `access_point`. A link that is
    /// up gets the new addresses for a 0x4301 it has not sent yet; one whose 0x4301 named
    /// the old addresses, and whose phone has not connected since, ends
    /// ([`Ended::Readdressed`]). A link keeps the channel it started with: 0x5703 goes out
    /// once the phone asks for it, and iPhones connect with a channel of 0 too.
    pub fn set_access_point(&self, access_point: AccessPoint) {
        self.access_point.send_replace(access_point);
    }

    /// On a shared network: when the phone has not opened the CarPlay session
    /// [`NO_CONNECTION_WAIT`](carplay_iap2::shared_network::NO_CONNECTION_WAIT) after being
    /// asked over Bluetooth, sends `watch`'s message to `notify`, whose receiver says why
    /// (`watch` takes the phone to be off the network, or the network to keep devices
    /// apart, which the receiver checks against what it knows of the host's network).
    #[must_use]
    pub fn with_connection_watch(
        mut self,
        watch: ConnectionWatch,
        notify: mpsc::UnboundedSender<String>,
    ) -> Self {
        self.no_connection = Some((watch, notify));
        self
    }

    /// Records what the phone reports over iAP2 (device details, and any event without a
    /// handler of its own) in `metadata`.
    #[must_use]
    pub fn with_metadata(mut self, metadata: Metadata) -> Self {
        self.metadata = Some(metadata);
        self
    }

    /// The Bluetooth links left with no network to send the phone to, for
    /// [`no_network_finding`]: a link is in it from when that happens until a network that
    /// can be used arrives (the phone's late answer) or the link ends.
    pub fn without_network(&self) -> watch::Receiver<BTreeMap<u64, NoNetwork>> {
        self.without_network.subscribe()
    }

    /// Forgets what the phone reported (it went away) and removes it from the metadata.
    pub fn clear_reported(&self) {
        *self.reported.lock().unwrap_or_else(PoisonError::into_inner) = Reported::default();
        if let Some(metadata) = &self.metadata {
            metadata.clear(reported::SECTIONS);
            metadata.clear_artwork();
        }
    }

    fn accessory(&self, profile: LinkProfile) -> Result<Accessory> {
        Accessory::new(self.link_config(profile), self.coprocessor.clone(), profile)
            .context("creating the iAP2 accessory")
    }

    /// The configuration for one link. Only the Bluetooth link asks the phone for its Wi-Fi
    /// network: iAP2 inside the CarPlay session runs once the phone is already on it, and
    /// asking there would show the iPhone's consent prompt a second time.
    fn link_config(&self, profile: LinkProfile) -> AccessoryConfig {
        let mut config = self.config.clone();
        let access_point = self.access_point.borrow();
        config.wifi.clone_from(&access_point.wifi);
        config.ask_device_for_wifi.clone_from(&access_point.ask);
        if let Some(start) = &mut config.start_session {
            start.ip_addresses.clone_from(&access_point.addresses);
        }
        if profile != LinkProfile::Bluetooth {
            config.ask_device_for_wifi = None;
        }
        config
    }
}

/// Byte transport under the accessory.
trait Transport {
    /// Next received bytes; `None` when the peer closed.
    async fn recv(&mut self) -> Option<std::io::Result<Bytes>>;
    /// Writes bytes.
    async fn send(&mut self, data: Bytes) -> std::io::Result<()>;
}

/// Serves one Bluetooth RFCOMM connection until it closes.
#[cfg(target_os = "linux")]
pub async fn serve(
    connection: carplay_bluetooth::Iap2Connection,
    setup: &Iap2Setup,
) -> Result<Ended> {
    struct Rfcomm {
        stream: carplay_bluetooth::Iap2Stream,
        buffer: BytesMut,
    }
    impl Transport for Rfcomm {
        async fn recv(&mut self) -> Option<std::io::Result<Bytes>> {
            use tokio::io::AsyncReadExt as _;
            self.buffer.reserve(4096);
            match self.stream.read_buf(&mut self.buffer).await {
                Ok(0) => None,
                Ok(_) => Some(Ok(self.buffer.split().freeze())),
                // RFCOMM reports the phone hanging up as a reset; that is a normal close.
                Err(err)
                    if matches!(
                        err.kind(),
                        std::io::ErrorKind::ConnectionReset
                            | std::io::ErrorKind::ConnectionAborted
                            | std::io::ErrorKind::NotConnected
                    ) =>
                {
                    None
                }
                Err(err) => Some(Err(err)),
            }
        }
        async fn send(&mut self, data: Bytes) -> std::io::Result<()> {
            use tokio::io::AsyncWriteExt as _;
            self.stream.write_all(&data).await
        }
    }
    let mut accessory = setup.accessory(LinkProfile::Bluetooth)?;
    let mut transport = Rfcomm {
        stream: connection.stream,
        buffer: BytesMut::with_capacity(8192),
    };
    drive(&mut accessory, &mut transport, setup, BLUETOOTH).await
}

/// Serves the iAP2 link inside a CarPlay session until the tunnel closes.
pub async fn serve_tunnel(
    inbound: mpsc::UnboundedReceiver<Bytes>,
    handle: SessionHandle,
    setup: &Iap2Setup,
) -> Result<()> {
    struct Tunnel {
        inbound: mpsc::UnboundedReceiver<Bytes>,
        handle: SessionHandle,
    }
    impl Transport for Tunnel {
        async fn recv(&mut self) -> Option<std::io::Result<Bytes>> {
            self.inbound.recv().await.map(Ok)
        }
        fn send(&mut self, data: Bytes) -> impl Future<Output = std::io::Result<()>> {
            // Queued on the session; nothing to wait for.
            self.handle.send_iap2(data);
            std::future::ready(Ok(()))
        }
    }
    let mut accessory = setup.accessory(LinkProfile::ZeroAck)?;
    let mut transport = Tunnel { inbound, handle };
    drive(&mut accessory, &mut transport, setup, "session")
        .await
        .map(|_| ())
}

async fn drive(
    accessory: &mut Accessory,
    transport: &mut impl Transport,
    setup: &Iap2Setup,
    over: &'static str,
) -> Result<Ended> {
    accessory.start(Instant::now());
    // After asking the phone to start CarPlay over Bluetooth: when to check that it did,
    // and the session count at the time of asking.
    let mut start_check: Option<(Instant, u64)> = None;
    // Over Bluetooth, from the link first coming up until identification and authentication
    // are through: when to give up on the phone.
    let mut bootstrap_deadline: Option<Instant> = None;
    // On a shared network, the same for the shorter wait that says why.
    let mut watch = setup.no_connection.as_ref().map(|(watch, _)| watch.clone());
    let mut watched_from = 0;
    let mut unshared = Unshared::new(setup);
    // Where the phone is sent now; seen once at the start, as it may have changed since
    // the accessory was made.
    let mut access_point = setup.access_point.subscribe();
    access_point.mark_changed();
    // The addresses the last 0x4301 on this link named.
    let mut sent_to: Option<Vec<IpAddr>> = None;
    loop {
        while let Some(data) = accessory.poll_transmit(Instant::now()) {
            match tokio::time::timeout(setup.write_wait, transport.send(data)).await {
                Ok(written) => written.context("iAP2 write")?,
                Err(_) => bail!(
                    "the phone took nothing written to it for {} s",
                    setup.write_wait.as_secs()
                ),
            }
        }
        while let Some(event) = accessory.poll_event() {
            // The phone named its own network: that is where it is sent now.
            if let AccessoryEvent::SharedNetwork(Ok(network)) = &event
                && let Some(watch) = &mut watch
            {
                watch.set_ssid(network.ssid.clone());
            }
            if over == BLUETOOTH && matches!(event, AccessoryEvent::LinkConnected(_)) {
                // Not again for a link the phone reset before the bootstrap was through.
                bootstrap_deadline.get_or_insert_with(|| Instant::now() + setup.bootstrap_wait);
            }
            if over == BLUETOOTH {
                unshared.on_event(&event, accessory.config().wifi.is_some());
            }
            if matches!(event, AccessoryEvent::StartSessionSent) {
                sent_to = accessory
                    .config()
                    .start_session
                    .as_ref()
                    .map(|start| start.ip_addresses.clone());
            }
            if over == BLUETOOTH && matches!(event, AccessoryEvent::StartSessionSent) {
                start_check = Some((
                    Instant::now() + setup.start_session_wait,
                    *setup.sessions.borrow(),
                ));
                if let Some(watch) = &mut watch {
                    watch.start_session_sent(Instant::now());
                    watched_from = *setup.sessions.borrow();
                }
            }
            on_event(event, setup, over)?;
        }
        if over == BLUETOOTH {
            unshared.sync();
        }
        if accessory.identification_state() == IdentificationState::Accepted
            && accessory.authentication_state() == AuthenticationState::Succeeded
        {
            bootstrap_deadline = None;
        }
        let deadline = accessory.poll_timeout();
        tokio::select! {
            received = transport.recv() => match received {
                Some(Ok(data)) => accessory.handle_input(&data, Instant::now()),
                Some(Err(err)) => return Err(err).context("iAP2 read"),
                None => {
                    info!(over, "iAP2 connection closed by the phone");
                    return Ok(Ended::Closed);
                }
            },
            () = sleep_until(deadline) => accessory.handle_timeout(Instant::now()),
            Ok(()) = access_point.changed() => {
                let addresses = access_point.borrow_and_update().addresses.clone();
                readdress(accessory, &addresses, over);
                // Waiting for the phone that was sent to the old addresses (`start_check`
                // is only set over Bluetooth).
                if sent_to.as_ref().is_some_and(|sent| *sent != addresses)
                    && start_check.is_some_and(|(_, before)| *setup.sessions.borrow() == before)
                {
                    info!(
                        over,
                        "this computer's address changed after the phone was sent to it; \
                         dropping Bluetooth so the phone is sent to the new one"
                    );
                    return Ok(Ended::Readdressed);
                }
            }
            () = sleep_until(bootstrap_deadline) => {
                warn!(
                    over,
                    identification = ?accessory.identification_state(),
                    authentication = ?accessory.authentication_state(),
                    "the phone went quiet: iAP2 identification and authentication were not \
                     through {} s after the link came up",
                    setup.bootstrap_wait.as_secs()
                );
                return Ok(Ended::BootstrapStalled);
            }
            () = sleep_until(start_check.map(|(at, _)| at)) => {
                if let Some((_, before)) = start_check.take()
                    && *setup.sessions.borrow() == before
                {
                    warn!(
                        over,
                        "the phone did not start CarPlay within {} s of being asked",
                        setup.start_session_wait.as_secs()
                    );
                    return Ok(Ended::StartIgnored);
                }
            }
            () = sleep_until(watch.as_ref().and_then(ConnectionWatch::poll_timeout)) => {
                if let Some(watch) = &mut watch {
                    if *setup.sessions.borrow() == watched_from {
                        if let Some(message) = watch.handle_timeout(Instant::now()) {
                            report_no_connection(setup, over, message);
                        }
                    } else {
                        watch.connected();
                    }
                }
            }
        }
    }
}

/// On a shared network, one Bluetooth link: whether it is left with no network to send the
/// phone to after asking it, in [`Iap2Setup::without_network`] from then until a network
/// that can be used arrives or the link ends (this is dropped).
struct Unshared<'a> {
    setup: &'a Iap2Setup,
    link: u64,
    /// What the phone answered last when asked for its network, on this link or on one
    /// before it on the same connection.
    outcome: Option<DeviceWifiOutcome>,
    /// The phone was asked on the current link (it is asked again after a reset).
    asked: bool,
    /// Why no network is left to hand over, while that is so.
    error: Option<SharedNetworkError>,
}

impl<'a> Unshared<'a> {
    fn new(setup: &'a Iap2Setup) -> Self {
        Self {
            setup,
            link: setup.links.fetch_add(1, Ordering::Relaxed),
            outcome: None,
            asked: false,
            error: None,
        }
    }

    /// Follows one event; [`Unshared::sync`] then shows where that leaves the link.
    /// `has_network`: the accessory has a network to hand over all the same.
    fn on_event(&mut self, event: &AccessoryEvent, has_network: bool) {
        match event {
            // An answer after the wait replaces the one before.
            AccessoryEvent::DeviceWifi(outcome) => {
                self.outcome = Some(outcome.clone());
                self.asked = true;
            }
            // The phone is asked again on the new link.
            AccessoryEvent::LinkReset => self.asked = false,
            AccessoryEvent::SharedNetwork(Err(err)) if !has_network && self.asked => {
                self.error = Some(err.clone());
            }
            AccessoryEvent::SharedNetwork(Ok(_)) => self.error = None,
            _ => {}
        }
    }

    /// Puts the link in [`Iap2Setup::without_network`] while it is left with no network,
    /// with what the phone answered last, and takes it out once it is not. Called after
    /// each batch of events, so that a late answer naming a network that can be used and
    /// that network's choice are taken in together.
    fn sync(&self) {
        let (Some(error), Some(outcome)) = (&self.error, &self.outcome) else {
            self.clear();
            return;
        };
        let entry = NoNetwork {
            outcome: outcome.clone(),
            error: error.clone(),
        };
        self.setup.without_network.send_if_modified(|waiting| {
            waiting.insert(self.link, entry.clone()).as_ref() != Some(&entry)
        });
    }

    fn clear(&self) {
        self.setup
            .without_network
            .send_if_modified(|waiting| waiting.remove(&self.link).is_some());
    }
}

impl Drop for Unshared<'_> {
    fn drop(&mut self) {
        self.clear();
    }
}

/// The details of [`no_network_finding`]: what the phone answered, why no network is left,
/// and what to set.
fn no_network_reason(outcome: &DeviceWifiOutcome, err: &SharedNetworkError) -> String {
    let answer = match outcome {
        DeviceWifiOutcome::Answered { ssid, problem } => match problem {
            Some(problem) => {
                format!("The iPhone named \"{ssid}\", which cannot be used: {problem}")
            }
            None => format!("The iPhone named \"{ssid}\""),
        },
        DeviceWifiOutcome::Declined => {
            "The iPhone's user declined to share its Wi-Fi network (0x5701 status 1)".to_owned()
        }
        DeviceWifiOutcome::Unavailable => {
            "The iPhone had no Wi-Fi network to share (0x5701)".to_owned()
        }
        DeviceWifiOutcome::TimedOut => {
            "The iPhone did not answer RequestWiFiInformation (0x5700) in time".to_owned()
        }
    };
    format!(
        "{answer}; {err}. Set wifi.shared.ssid and wifi.shared.passphrase in carplay.toml to \
         the network the iPhone uses, then start CarPlay again."
    )
}

/// Passes on that the phone did not connect on a shared network; the receiver logs why.
fn report_no_connection(setup: &Iap2Setup, over: &'static str, message: String) {
    debug!(over, "{message}");
    if let Some((_, notify)) = &setup.no_connection {
        let _ = notify.send(message);
    }
}

/// Gives `accessory` the receiver's `addresses` for the 0x4301 it sends next, if they are
/// new to it.
fn readdress(accessory: &mut Accessory, addresses: &[IpAddr], over: &'static str) {
    let Some(start) = accessory
        .config()
        .start_session
        .as_ref()
        .filter(|start| start.ip_addresses != addresses)
    else {
        return;
    };
    let start = StartSessionInfo {
        ip_addresses: addresses.to_vec(),
        ..start.clone()
    };
    if let Err(err) = accessory.set_start_session(start) {
        warn!(over, "the new addresses cannot be sent to the phone: {err}");
    }
}

async fn sleep_until(deadline: Option<Instant>) {
    match deadline {
        Some(deadline) => tokio::time::sleep_until(tokio::time::Instant::from_std(deadline)).await,
        None => std::future::pending().await,
    }
}

fn on_event(event: AccessoryEvent, setup: &Iap2Setup, over: &'static str) -> Result<()> {
    if let Some(metadata) = &setup.metadata {
        let applied = setup
            .reported
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .apply(&event, metadata);
        if !applied {
            record_metadata(metadata, &event, over);
        }
    }
    match event {
        AccessoryEvent::LinkConnected(params) => {
            info!(over, ?params, "iAP2 link connected");
        }
        AccessoryEvent::LinkReset => info!(over, "iAP2 link reset by the phone"),
        AccessoryEvent::LinkFailed(failure) => bail!("iAP2 link failed: {failure:?}"),
        AccessoryEvent::IdentificationSent { reduced } => {
            debug!(over, reduced, "iAP2 identification sent");
        }
        AccessoryEvent::IdentificationAccepted => info!(over, "iAP2 identification accepted"),
        AccessoryEvent::IdentificationRejected { rejected, retrying } => {
            warn!(over, ?rejected, retrying, "iAP2 identification rejected");
            if !retrying {
                bail!("the phone rejected identification (parameters {rejected:?})");
            }
        }
        AccessoryEvent::AuthenticationSucceeded => {
            info!(
                over,
                "iAP2 authentication succeeded (the phone accepted the MFi identity)"
            );
        }
        AccessoryEvent::AuthenticationFailed => {
            bail!("the phone rejected MFi authentication");
        }
        AccessoryEvent::WifiCredentialsRequested => {
            debug!(over, "the phone asked for the Wi-Fi network");
        }
        AccessoryEvent::WifiCredentialsSent => info!(over, "sent the Wi-Fi network to the phone"),
        AccessoryEvent::WirelessCarPlayAvailable(available) => {
            info!(over, available, "wireless CarPlay availability");
        }
        AccessoryEvent::DeviceTransportIdentifiers { bluetooth, .. } => {
            if let Some(bluetooth) = bluetooth
                && let Err(err) = setup.state.remember_phone(&bluetooth, None)
            {
                warn!("{err:#}");
            }
        }
        AccessoryEvent::DeviceName(name) => info!(over, name, "phone name"),
        AccessoryEvent::CarPlayAvailability(availability) => {
            debug!(over, ?availability, "CarPlay availability");
        }
        AccessoryEvent::StartSessionSent => {
            info!(over, "asked the phone to start CarPlay");
        }
        AccessoryEvent::DeviceWifiRequested => info!(
            over,
            "asked the phone which Wi-Fi network it is on (iOS asks its user to allow it)"
        ),
        AccessoryEvent::DeviceWifi(outcome) => match outcome {
            DeviceWifiOutcome::Answered {
                ssid,
                problem: None,
            } => {
                info!(over, ssid, "the phone named its Wi-Fi network");
            }
            DeviceWifiOutcome::Answered {
                ssid,
                problem: Some(problem),
            } => warn!(
                over,
                ssid, "the phone named a Wi-Fi network that cannot be used: {problem}"
            ),
            DeviceWifiOutcome::Declined => {
                info!(over, "the phone's user declined to share its Wi-Fi network");
            }
            DeviceWifiOutcome::Unavailable => {
                info!(over, "the phone had no Wi-Fi network to share");
            }
            DeviceWifiOutcome::TimedOut => {
                info!(
                    over,
                    "the phone did not say which Wi-Fi network it is on in time"
                );
            }
        },
        AccessoryEvent::SharedNetwork(Ok(network)) => {
            info!(
                over,
                ssid = network.ssid,
                "the phone is sent to this network"
            );
            // Remembered, so the network's next start need not ask (iOS asks its user each
            // time); until then each Bluetooth link asks again.
            if network.passphrase_origin == Origin::Device
                && !network.passphrase.is_empty()
                && let Err(err) = setup
                    .state
                    .remember_network(&network.ssid, &network.passphrase)
            {
                warn!("{err:#}");
            }
        }
        AccessoryEvent::SharedNetwork(Err(err)) => {
            warn!(over, "no network to send the phone to: {err}");
        }
        AccessoryEvent::Error(err) => warn!(over, %err, "iAP2"),
        other => debug!(over, event = %reported::summary(&other), "iAP2 event"),
    }
    Ok(())
}

/// Passes what the phone reports over iAP2 to the metadata document, apart from what
/// [`Reported`] keeps: device details into `device`, everything else into the event log.
fn record_metadata(metadata: &Metadata, event: &AccessoryEvent, over: &'static str) {
    use serde_json::json;
    let source = if over == BLUETOOTH {
        "iap2-bluetooth"
    } else {
        "iap2"
    };
    match event {
        AccessoryEvent::DeviceName(name) => metadata.merge("device", json!({ "name": name })),
        AccessoryEvent::DeviceLanguage(language) => {
            metadata.merge("device", json!({ "language": language }));
        }
        AccessoryEvent::DeviceUuid(uuid) => metadata.merge("device", json!({ "uuid": uuid })),
        AccessoryEvent::DeviceTime(time) => {
            metadata.merge("device", json!({ "time": format!("{time:?}") }));
        }
        AccessoryEvent::DeviceTransportIdentifiers { bluetooth, usb } => metadata.merge(
            "device",
            json!({ "bluetoothAddress": bluetooth, "usbIdentifier": usb }),
        ),
        AccessoryEvent::WirelessCarPlayAvailable(available) => {
            metadata.merge("device", json!({ "wirelessCarPlay": available }));
        }
        AccessoryEvent::CarPlayAvailability(availability) => {
            metadata.merge(
                "device",
                json!({ "carPlayAvailability": format!("{availability:?}") }),
            );
        }
        other => metadata.log(source, "event", json!(reported::summary(other))),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use carplay_airplay::info::{DisplayInfo, SOURCE_VERSION, default_audio_formats};
    use carplay_iap2::accessory::WifiSecurity;
    use carplay_iap2::device::{Device, DeviceConfig};

    /// One end of an in-memory byte pipe.
    struct Pipe {
        inbound: mpsc::UnboundedReceiver<Bytes>,
        outbound: mpsc::UnboundedSender<Bytes>,
    }

    impl Transport for Pipe {
        async fn recv(&mut self) -> Option<std::io::Result<Bytes>> {
            self.inbound.recv().await.map(Ok)
        }
        fn send(&mut self, data: Bytes) -> impl Future<Output = std::io::Result<()>> {
            let _ = self.outbound.send(data);
            std::future::ready(Ok(()))
        }
    }

    fn pipe() -> (Pipe, Pipe) {
        let (a_tx, a_rx) = mpsc::unbounded_channel();
        let (b_tx, b_rx) = mpsc::unbounded_channel();
        (
            Pipe {
                inbound: a_rx,
                outbound: b_tx,
            },
            Pipe {
                inbound: b_rx,
                outbound: a_tx,
            },
        )
    }

    fn setup(name: &str, wait: Duration) -> (Iap2Setup, watch::Sender<u64>) {
        setup_with(
            name,
            wait,
            AccessPoint {
                wifi: Some(WifiCredentials {
                    ssid: "Test-0001".into(),
                    passphrase: "correct horse".into(),
                    channel: 36,
                    security: WifiSecurity::Wpa2Personal,
                }),
                addresses: vec![IpAddr::from([10, 122, 81, 1])],
                ask: None,
            },
        )
    }

    fn setup_with(
        name: &str,
        wait: Duration,
        access_point: AccessPoint,
    ) -> (Iap2Setup, watch::Sender<u64>) {
        let dir = std::env::temp_dir().join(format!("carplay-iap2-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let state = Arc::new(State::open(&dir).unwrap());
        let identity = state.accessory_identity();
        let info = ReceiverInfo {
            device_id: "02:00:00:00:00:01".parse().unwrap(),
            pairing_id: identity.pairing_id().to_owned(),
            public_key: identity.public_key().to_bytes(),
            name: "Test Car".into(),
            model: "CarPlay".into(),
            manufacturer: "Test".into(),
            source_version: SOURCE_VERSION.into(),
            firmware_revision: "0.1.0".into(),
            bluetooth_address: None,
            display: DisplayInfo {
                uuid: "e5f7a68d-7b0f-4305-984b-974f677a150b".into(),
                width_pixels: 800,
                height_pixels: 480,
                width_mm: 154,
                height_mm: 92,
                max_fps: 60,
                input: carplay_airplay::info::InputMode::default(),
            },
            audio_formats: default_audio_formats(),
            night_mode: false,
            right_hand_drive: false,
            oem_app: None,
        };
        let (sessions_started, sessions) = watch::channel(0);
        let mut setup = Iap2Setup::new(
            &info,
            [2, 0, 0, 0, 0, 2],
            access_point,
            7000,
            Arc::new(carplay_mfi::testing::coprocessor()),
            state,
            sessions,
        )
        .unwrap();
        setup.start_session_wait = wait;
        (setup, sessions_started)
    }

    #[test]
    fn only_the_bluetooth_link_asks_the_phone_for_its_network() {
        use carplay_iap2::shared_network::{HostNetwork, SharedSettings};
        let (setup, _sessions) = setup_with(
            "ask-per-link",
            Duration::from_millis(100),
            AccessPoint {
                wifi: None,
                addresses: vec![IpAddr::from([192, 168, 1, 219])],
                ask: Some(DeviceWifiRequest::new(
                    HostNetwork::default(),
                    SharedSettings::default(),
                )),
            },
        );
        assert!(
            setup
                .link_config(LinkProfile::Bluetooth)
                .ask_device_for_wifi
                .is_some()
        );
        assert!(
            setup
                .link_config(LinkProfile::ZeroAck)
                .ask_device_for_wifi
                .is_none()
        );
    }

    /// A simulated iPhone: runs the bootstrap; once asked to start CarPlay it calls
    /// `on_start`, then hangs up after `linger` (or when the accessory hangs up).
    async fn phone(pipe: Pipe, linger: Duration, on_start: impl FnOnce()) {
        phone_with(DeviceConfig::default(), pipe, linger, on_start).await;
    }

    async fn phone_with(
        config: DeviceConfig,
        mut pipe: Pipe,
        linger: Duration,
        on_start: impl FnOnce(),
    ) {
        let mut device = Device::new(config);
        let mut on_start = Some(on_start);
        let mut hang_up: Option<Instant> = None;
        loop {
            while let Some(data) = device.poll_transmit(Instant::now()) {
                let _ = pipe.outbound.send(data);
            }
            while device.poll_event().is_some() {}
            if hang_up.is_none() && device.summary().start_session.is_some() {
                if let Some(on_start) = on_start.take() {
                    on_start();
                }
                hang_up = Some(Instant::now() + linger);
            }
            tokio::select! {
                data = pipe.inbound.recv() => match data {
                    Some(data) => device.handle_input(&data, Instant::now()),
                    None => return,
                },
                () = sleep_until(device.poll_timeout()) => device.handle_timeout(Instant::now()),
                () = sleep_until(hang_up) => return,
            }
        }
    }

    async fn run(setup: &Iap2Setup, receiver: Pipe) -> Result<Ended> {
        let mut accessory = setup.accessory(LinkProfile::Bluetooth)?;
        let mut transport = receiver;
        tokio::time::timeout(
            Duration::from_secs(10),
            drive(&mut accessory, &mut transport, setup, BLUETOOTH),
        )
        .await
        .context("timed out")?
    }

    #[tokio::test]
    async fn a_phone_that_ignores_start_session_is_dropped() {
        let (setup, _sessions) = setup("ignored", Duration::from_millis(300));
        let (receiver, phone_end) = pipe();
        let phone = tokio::spawn(phone(phone_end, Duration::from_secs(30), || {}));
        assert_eq!(run(&setup, receiver).await.unwrap(), Ended::StartIgnored);
        phone.abort();
    }

    #[tokio::test]
    async fn a_phone_that_does_not_connect_on_a_shared_network_is_explained() {
        let (setup, _sessions) = setup("shared-silent", Duration::from_millis(400));
        let (notify, mut notices) = mpsc::unbounded_channel();
        let setup = setup.with_connection_watch(
            ConnectionWatch::new("Home").with_wait(Duration::from_millis(100)),
            notify,
        );
        let (receiver, phone_end) = pipe();
        let phone = tokio::spawn(phone(phone_end, Duration::from_secs(30), || {}));
        assert_eq!(run(&setup, receiver).await.unwrap(), Ended::StartIgnored);
        let message = notices.try_recv().unwrap();
        assert!(message.contains("not on \"Home\""), "{message}");
        assert!(message.contains("client isolation"), "{message}");
        assert!(notices.try_recv().is_err(), "once");
        phone.abort();
    }

    #[tokio::test]
    async fn a_phone_that_connects_on_a_shared_network_is_not_reported() {
        let (setup, sessions) = setup("shared-connects", Duration::from_millis(300));
        let (notify, mut notices) = mpsc::unbounded_channel();
        let setup = setup.with_connection_watch(
            ConnectionWatch::new("Home").with_wait(Duration::from_millis(100)),
            notify,
        );
        let (receiver, phone_end) = pipe();
        let phone = tokio::spawn(phone(phone_end, Duration::from_millis(900), move || {
            sessions.send_modify(|n| *n += 1);
        }));
        assert_eq!(run(&setup, receiver).await.unwrap(), Ended::Closed);
        assert!(notices.try_recv().is_err());
        phone.await.unwrap();
    }

    #[tokio::test]
    async fn a_phone_asked_for_its_network_is_sent_there_and_remembered() {
        use carplay_iap2::control::wifi::{
            WifiInformation, WifiInformationLayout, WifiInformationStatus,
        };
        use carplay_iap2::shared_network::{HostNetwork, SharedSettings};
        // A host on Ethernet with nothing set: only the phone can name the network.
        let (setup, _sessions) = setup_with(
            "shared-ask",
            Duration::from_millis(400),
            AccessPoint {
                wifi: None,
                addresses: vec![IpAddr::from([192, 168, 1, 219])],
                ask: Some(DeviceWifiRequest::new(
                    HostNetwork::default(),
                    SharedSettings::default(),
                )),
            },
        );
        let (notify, mut notices) = mpsc::unbounded_channel();
        let setup = setup.with_connection_watch(
            ConnectionWatch::new("").with_wait(Duration::from_millis(100)),
            notify,
        );
        let answer = WifiInformation {
            status: WifiInformationStatus::Success,
            ssid: Some("PhoneNet".into()),
            passphrase: Some("phone password".into()),
            security_type: None,
            layout: Some(WifiInformationLayout::SsidFirst),
        };
        let (receiver, phone_end) = pipe();
        let phone = tokio::spawn(phone_with(
            DeviceConfig {
                wifi_information: Some(answer),
                ..DeviceConfig::default()
            },
            phone_end,
            Duration::from_secs(30),
            || {},
        ));
        let without_network = setup.without_network();
        assert_eq!(run(&setup, receiver).await.unwrap(), Ended::StartIgnored);
        assert!(
            !without_network.has_changed().unwrap(),
            "a network the phone named that can be used raises no finding"
        );
        let message = notices.try_recv().unwrap();
        assert!(message.contains("not on \"PhoneNet\""), "{message}");
        let remembered = crate::state::remembered_networks(setup.state.path().parent().unwrap());
        assert_eq!(remembered.len(), 1);
        assert_eq!(
            (
                remembered[0].ssid.as_str(),
                remembered[0].passphrase.as_str()
            ),
            ("PhoneNet", "phone password")
        );
        phone.abort();
    }

    /// A host on Ethernet with nothing set, whose phone is asked for its network and waits
    /// `wait` for the answer.
    fn ethernet_asking(name: &str, wait: Duration) -> (Iap2Setup, watch::Sender<u64>) {
        use carplay_iap2::shared_network::{HostNetwork, SharedSettings};
        let mut ask = DeviceWifiRequest::new(HostNetwork::default(), SharedSettings::default());
        ask.wait = wait;
        setup_with(
            name,
            Duration::from_millis(400),
            AccessPoint {
                wifi: None,
                addresses: vec![IpAddr::from([192, 168, 1, 219])],
                ask: Some(ask),
            },
        )
    }

    /// On Ethernet with nothing set, the phone declines to share its network: nothing can
    /// be handed over, so the link waits with the finding up, and the finding goes when the
    /// link ends.
    #[tokio::test]
    async fn a_phone_that_declines_on_ethernet_raises_the_finding_until_the_link_ends() {
        use carplay_iap2::control::wifi::{WifiInformation, WifiInformationStatus};
        let (setup, _sessions) = ethernet_asking("declined", Duration::from_secs(5));
        let mut waiting = setup.without_network();
        let (receiver, phone_end) = pipe();
        let phone = tokio::spawn(phone_with(
            DeviceConfig {
                wifi_information: Some(WifiInformation::status_only(
                    WifiInformationStatus::UserDeclined,
                )),
                ..DeviceConfig::default()
            },
            phone_end,
            Duration::from_secs(30),
            || {},
        ));
        let link = run(&setup, receiver);
        tokio::pin!(link);
        tokio::select! {
            ended = &mut link => panic!("the link ended first: {ended:?}"),
            raised = waiting.wait_for(|w| !w.is_empty()) => raised.map(|_| ()).unwrap(),
        }
        let finding = no_network_finding(&waiting.borrow_and_update()).unwrap();
        assert_eq!(finding.id, NO_NETWORK_FINDING);
        let english = carplay_ui::Language::English;
        assert_eq!(
            finding.title.render(english),
            "Your iPhone didn\u{2019}t share its Wi-Fi network"
        );
        assert!(
            finding.technical.contains("declined"),
            "{}",
            finding.technical
        );
        assert!(
            finding.technical.contains("wifi.shared.ssid"),
            "{}",
            finding.technical
        );
        // No setting names or message numbers outside the details.
        for text in [
            finding.title.render(english),
            finding.detail.render(english),
        ] {
            assert!(!text.contains("wifi.") && !text.contains("0x"), "{text}");
        }
        // The phone hangs up.
        phone.abort();
        assert_eq!(link.await.unwrap(), Ended::Closed);
        assert!(waiting.has_changed().unwrap());
        assert_eq!(no_network_finding(&waiting.borrow_and_update()), None);
    }

    /// The phone is slow to answer: past the wait nothing can be handed over and the
    /// finding goes up; the late answer names a network that can be used, so it goes again
    /// while the link carries on.
    #[tokio::test]
    async fn a_late_answer_clears_the_finding() {
        use carplay_iap2::control::wifi::{
            WifiInformation, WifiInformationLayout, WifiInformationStatus,
        };
        let (setup, sessions) = ethernet_asking("late", Duration::from_millis(100));
        let mut waiting = setup.without_network();
        let (receiver, phone_end) = pipe();
        let phone = tokio::spawn(phone_with(
            DeviceConfig {
                wifi_information: Some(WifiInformation {
                    status: WifiInformationStatus::Success,
                    ssid: Some("PhoneNet".into()),
                    passphrase: Some("phone password".into()),
                    security_type: None,
                    layout: Some(WifiInformationLayout::SsidFirst),
                }),
                wifi_information_delay: Duration::from_millis(500),
                ..DeviceConfig::default()
            },
            phone_end,
            Duration::from_millis(300),
            move || sessions.send_modify(|n| *n += 1),
        ));
        let link = run(&setup, receiver);
        tokio::pin!(link);
        tokio::select! {
            ended = &mut link => panic!("the link ended first: {ended:?}"),
            raised = waiting.wait_for(|w| !w.is_empty()) => raised.map(|_| ()).unwrap(),
        }
        let finding = no_network_finding(&waiting.borrow_and_update()).unwrap();
        assert!(
            finding.technical.contains("did not answer"),
            "{}",
            finding.technical
        );
        tokio::select! {
            ended = &mut link => panic!("the link ended first: {ended:?}"),
            cleared = waiting.wait_for(BTreeMap::is_empty) => cleared.map(|_| ()).unwrap(),
        }
        // The late answer went out to the phone, which started CarPlay and hung up.
        assert_eq!(link.await.unwrap(), Ended::Closed);
        phone.await.unwrap();
    }

    /// The finding goes up only when the phone was asked and nothing can be handed over,
    /// and comes down when a network that can be used arrives or the link ends.
    #[test]
    fn the_finding_follows_the_link() {
        use carplay_iap2::shared_network::{SharedNetwork, SharedNetworkError};
        /// One batch of events, as `drive` takes them in.
        fn follow(link: &mut Unshared<'_>, events: &[(&AccessoryEvent, bool)]) {
            for (event, has_network) in events {
                link.on_event(event, *has_network);
            }
            link.sync();
        }
        let (setup, _sessions) = ethernet_asking("unshared", Duration::from_secs(5));
        let waiting = setup.without_network();
        let shown = || no_network_finding(&waiting.borrow()).is_some();
        let no_ssid = AccessoryEvent::SharedNetwork(Err(SharedNetworkError::NoSsid));
        let mut link = Unshared::new(&setup);
        // Not asked on this link (identification left 0x5700 out): no finding.
        follow(&mut link, &[(&no_ssid, false)]);
        assert!(!shown());
        // Asked and declined, but a network can still be handed over: no finding.
        let declined = AccessoryEvent::DeviceWifi(DeviceWifiOutcome::Declined);
        follow(&mut link, &[(&declined, false), (&no_ssid, true)]);
        assert!(!shown());
        follow(&mut link, &[(&no_ssid, false)]);
        assert!(shown());
        // A network that can be used arrives.
        let network = SharedNetwork {
            ssid: "PhoneNet".into(),
            passphrase: "phone password".into(),
            security: WifiSecurity::Wpa2Personal,
            channel: 0,
            ssid_origin: Origin::Device,
            passphrase_origin: Origin::Device,
        };
        let chosen = AccessoryEvent::SharedNetwork(Ok(network));
        follow(&mut link, &[(&chosen, true)]);
        assert!(!shown());
        // Two links waiting: the finding stays until both have ended.
        follow(&mut link, &[(&no_ssid, false)]);
        let mut other = Unshared::new(&setup);
        let timed_out = AccessoryEvent::DeviceWifi(DeviceWifiOutcome::TimedOut);
        follow(&mut other, &[(&timed_out, false), (&no_ssid, false)]);
        drop(link);
        assert!(shown());
        drop(other);
        assert!(!shown());
    }

    /// The finding says what the phone answered last: an answer after the wait replaces
    /// the one shown, and one that names a network that cannot be used is not taken for a
    /// refusal. A late answer that names one that can be used, chosen in the same batch,
    /// takes the finding down without showing it first.
    #[test]
    fn the_finding_follows_the_latest_answer() {
        use carplay_iap2::shared_network::{SharedNetwork, SharedNetworkError};
        let (setup, _sessions) = ethernet_asking("answers", Duration::from_secs(5));
        let mut waiting = setup.without_network();
        let no_ssid = AccessoryEvent::SharedNetwork(Err(SharedNetworkError::NoSsid));
        let mut link = Unshared::new(&setup);
        link.on_event(
            &AccessoryEvent::DeviceWifi(DeviceWifiOutcome::TimedOut),
            false,
        );
        link.on_event(&no_ssid, false);
        link.sync();
        let english = carplay_ui::Language::English;
        let finding = no_network_finding(&waiting.borrow_and_update()).unwrap();
        assert_eq!(
            finding.title.render(english),
            "Your iPhone didn\u{2019}t share its Wi-Fi network"
        );
        // How to be asked again: a new Bluetooth link asks.
        let detail = finding.detail.render(english);
        assert!(
            detail.contains("To be asked again, turn *Bluetooth* off and on again on your iPhone."),
            "{detail}"
        );
        assert!(
            finding.technical.contains("in time"),
            "{}",
            finding.technical
        );
        // The user allows it late, but the network is open.
        link.on_event(
            &AccessoryEvent::DeviceWifi(DeviceWifiOutcome::Answered {
                ssid: "Caf\u{e9} *Free*".into(),
                problem: Some(SharedNetworkError::Open("Caf\u{e9} *Free*".into())),
            }),
            false,
        );
        link.sync();
        assert!(waiting.has_changed().unwrap());
        let finding = no_network_finding(&waiting.borrow_and_update()).unwrap();
        assert_eq!(
            finding.title.render(english),
            "CarPlay can\u{2019}t use your iPhone\u{2019}s Wi-Fi network"
        );
        // The name goes in as a placeholder's value, which the screen shows as it is.
        assert_eq!(
            finding.detail,
            carplay_ui::Message::new("finding.shared-network-not-shared.detail-unusable")
                .with("network", "Caf\u{e9} *Free*")
                .into()
        );
        let detail = finding.detail.render(english);
        assert_eq!(
            detail,
            "Your iPhone shared \u{201c}Caf\u{e9} *Free*\u{201d}, but CarPlay can\u{2019}t \
             work over that network. Details says why and what to change."
        );
        assert!(!detail.contains("allow"), "{detail}");
        assert!(
            finding.technical.contains("open network"),
            "{}",
            finding.technical
        );
        // The phone resets the link and is asked again: the last answer stays up meanwhile.
        link.on_event(&AccessoryEvent::LinkReset, false);
        link.sync();
        assert!(!waiting.has_changed().unwrap());
        // It names a network that can be used, chosen in the same batch.
        link.on_event(
            &AccessoryEvent::DeviceWifi(DeviceWifiOutcome::Answered {
                ssid: "PhoneNet".into(),
                problem: None,
            }),
            false,
        );
        let network = SharedNetwork {
            ssid: "PhoneNet".into(),
            passphrase: "phone password".into(),
            security: WifiSecurity::Wpa2Personal,
            channel: 0,
            ssid_origin: Origin::Device,
            passphrase_origin: Origin::Device,
        };
        link.on_event(&AccessoryEvent::SharedNetwork(Ok(network)), true);
        link.sync();
        assert_eq!(no_network_finding(&waiting.borrow_and_update()), None);
    }

    /// On Ethernet with nothing set, the phone shares an open network: it cannot be used,
    /// and the finding says so rather than that the phone did not share.
    #[tokio::test]
    async fn a_phone_that_shares_a_network_that_cannot_be_used_is_told_apart() {
        use carplay_iap2::control::wifi::{
            WifiInformation, WifiInformationLayout, WifiInformationStatus, WifiSecurityType,
        };
        let (setup, _sessions) = ethernet_asking("open-network", Duration::from_secs(5));
        let mut waiting = setup.without_network();
        let (receiver, phone_end) = pipe();
        let phone = tokio::spawn(phone_with(
            DeviceConfig {
                wifi_information: Some(WifiInformation {
                    status: WifiInformationStatus::Success,
                    ssid: Some("Cafe".into()),
                    passphrase: None,
                    security_type: Some(WifiSecurityType::None),
                    layout: Some(WifiInformationLayout::SecurityFirst),
                }),
                ..DeviceConfig::default()
            },
            phone_end,
            Duration::from_secs(30),
            || {},
        ));
        let link = run(&setup, receiver);
        tokio::pin!(link);
        tokio::select! {
            ended = &mut link => panic!("the link ended first: {ended:?}"),
            raised = waiting.wait_for(|w| !w.is_empty()) => raised.map(|_| ()).unwrap(),
        }
        let english = carplay_ui::Language::English;
        let finding = no_network_finding(&waiting.borrow_and_update()).unwrap();
        assert_eq!(
            finding.title.render(english),
            "CarPlay can\u{2019}t use your iPhone\u{2019}s Wi-Fi network"
        );
        let detail = finding.detail.render(english);
        assert!(detail.contains("\u{201c}Cafe\u{201d}"), "{detail}");
        assert!(
            finding.technical.contains("open network"),
            "{}",
            finding.technical
        );
        phone.abort();
        assert_eq!(link.await.unwrap(), Ended::Closed);
        assert_eq!(no_network_finding(&waiting.borrow_and_update()), None);
    }

    /// The phone acknowledges the certificate and goes quiet (seen on real iPhones): the
    /// link is given up once the bootstrap wait runs out.
    #[tokio::test]
    async fn a_phone_that_goes_quiet_during_the_bootstrap_is_dropped() {
        let (mut setup, _sessions) = setup("stalled", Duration::from_secs(30));
        setup.bootstrap_wait = Duration::from_millis(300);
        let (receiver, phone_end) = pipe();
        let phone = tokio::spawn(phone_with(
            DeviceConfig {
                stall_after_certificate: true,
                ..DeviceConfig::default()
            },
            phone_end,
            Duration::from_secs(30),
            || {},
        ));
        let asked = Instant::now();
        assert_eq!(
            run(&setup, receiver).await.unwrap(),
            Ended::BootstrapStalled
        );
        assert!(asked.elapsed() >= setup.bootstrap_wait);
        phone.abort();
    }

    /// A phone that resets the link more often than the bootstrap wait, bringing it up
    /// again each time without getting through identification and authentication, is
    /// given up on once the wait has passed since the link first came up. Before, each new
    /// link started the wait again, so such a phone was kept for as long as it went on.
    #[tokio::test]
    async fn a_phone_that_keeps_resetting_the_link_is_dropped() {
        use carplay_iap2::link::{Control, Packet};
        let (mut setup, _sessions) = setup("resetting", Duration::from_secs(30));
        setup.bootstrap_wait = Duration::from_millis(500);
        let (receiver, mut phone_end) = pipe();
        let phone = tokio::spawn(async move {
            let mut device = Device::new(DeviceConfig {
                stall_after_certificate: true,
                ..DeviceConfig::default()
            });
            let rst = Packet {
                control: Control::RST,
                seq: 0,
                ack: 0,
                session_id: 0,
                payload: Bytes::new(),
            }
            .encode()
            .unwrap();
            let mut reset = tokio::time::interval(Duration::from_millis(200));
            reset.tick().await;
            loop {
                while let Some(data) = device.poll_transmit(Instant::now()) {
                    let _ = phone_end.outbound.send(data);
                }
                while device.poll_event().is_some() {}
                tokio::select! {
                    data = phone_end.inbound.recv() => match data {
                        Some(data) => device.handle_input(&data, Instant::now()),
                        None => return,
                    },
                    () = sleep_until(device.poll_timeout()) => device.handle_timeout(Instant::now()),
                    _ = reset.tick() => {
                        let _ = phone_end.outbound.send(rst.clone());
                    }
                }
            }
        });
        let started = Instant::now();
        assert_eq!(
            run(&setup, receiver).await.unwrap(),
            Ended::BootstrapStalled
        );
        assert!(started.elapsed() < Duration::from_secs(3));
        phone.abort();
    }

    /// A bootstrap that is through ends the bootstrap wait: a phone that then takes longer
    /// than it to start CarPlay is kept.
    #[tokio::test]
    async fn a_phone_through_the_bootstrap_is_not_held_to_its_wait() {
        let (mut setup, sessions) = setup("bootstrapped", Duration::from_millis(600));
        setup.bootstrap_wait = Duration::from_millis(300);
        let (receiver, phone_end) = pipe();
        let phone = tokio::spawn(phone(phone_end, Duration::from_millis(900), move || {
            sessions.send_modify(|n| *n += 1);
        }));
        assert_eq!(run(&setup, receiver).await.unwrap(), Ended::Closed);
        phone.await.unwrap();
    }

    /// A phone that takes nothing written to it (an RFCOMM write waits while the phone
    /// grants no credits) is given up once a write has waited the write wait. Without that
    /// bound the write waited until the phone hung up, and no timer ran meanwhile, not even
    /// the link's own detect retries, which give up after 30 s.
    #[tokio::test]
    async fn a_phone_that_takes_nothing_is_dropped() {
        struct Unread;
        impl Transport for Unread {
            async fn recv(&mut self) -> Option<std::io::Result<Bytes>> {
                std::future::pending().await
            }
            async fn send(&mut self, _: Bytes) -> std::io::Result<()> {
                std::future::pending().await
            }
        }
        let (mut setup, _sessions) = setup("unread", Duration::from_secs(30));
        setup.write_wait = Duration::from_millis(200);
        let mut accessory = setup.accessory(LinkProfile::Bluetooth).unwrap();
        let err = tokio::time::timeout(
            Duration::from_secs(5),
            drive(&mut accessory, &mut Unread, &setup, BLUETOOTH),
        )
        .await
        .expect("the write wait ends the connection")
        .unwrap_err();
        assert!(err.to_string().contains("took nothing"), "{err:#}");
    }

    #[tokio::test]
    async fn a_phone_that_starts_a_session_is_kept() {
        let (setup, sessions) = setup("started", Duration::from_millis(300));
        let (receiver, phone_end) = pipe();
        let phone = tokio::spawn(phone(phone_end, Duration::from_millis(900), move || {
            sessions.send_modify(|n| *n += 1);
        }));
        // The phone hangs up well after the check; the check must not end the link.
        assert_eq!(run(&setup, receiver).await.unwrap(), Ended::Closed);
        phone.await.unwrap();
    }

    /// A phone that stays on the link, and sends the addresses of the first 0x4301 it gets
    /// to `sent_to`.
    async fn phone_sent_to(mut pipe: Pipe, sent_to: tokio::sync::oneshot::Sender<Vec<String>>) {
        let mut device = Device::new(DeviceConfig::default());
        let mut sent_to = Some(sent_to);
        loop {
            while let Some(data) = device.poll_transmit(Instant::now()) {
                let _ = pipe.outbound.send(data);
            }
            while device.poll_event().is_some() {}
            if let Some(start) = &device.summary().start_session
                && let Some(sent_to) = sent_to.take()
            {
                let wireless = start.wireless.as_ref().expect("the wireless endpoint");
                let _ = sent_to.send(wireless.ip_addresses.clone());
            }
            tokio::select! {
                data = pipe.inbound.recv() => match data {
                    Some(data) => device.handle_input(&data, Instant::now()),
                    None => return,
                },
                () = sleep_until(device.poll_timeout()) => device.handle_timeout(Instant::now()),
            }
        }
    }

    /// The access point of [`setup`] at another address.
    fn moved(setup: &Iap2Setup) -> AccessPoint {
        AccessPoint {
            addresses: vec![IpAddr::from([10, 122, 81, 7])],
            ..setup.access_point.borrow().clone()
        }
    }

    /// The host's address changed after the phone was sent to the old one: the link ends,
    /// and the next one sends the phone to the new address.
    #[tokio::test]
    async fn a_phone_sent_to_an_old_address_is_sent_to_the_new_one() {
        let (setup, _sessions) = setup("readdressed", Duration::from_secs(5));
        let setup = Arc::new(setup);
        let (receiver, phone_end) = pipe();
        let (sent_tx, sent) = tokio::sync::oneshot::channel();
        let phone = tokio::spawn(phone_sent_to(phone_end, sent_tx));
        let link = tokio::spawn({
            let setup = setup.clone();
            async move { run(&setup, receiver).await }
        });
        assert_eq!(sent.await.unwrap(), ["10.122.81.1"]);
        setup.set_access_point(moved(&setup));
        assert_eq!(link.await.unwrap().unwrap(), Ended::Readdressed);
        phone.abort();

        let (receiver, phone_end) = pipe();
        let (sent_tx, sent) = tokio::sync::oneshot::channel();
        let phone = tokio::spawn(phone_sent_to(phone_end, sent_tx));
        let link = tokio::spawn({
            let setup = setup.clone();
            async move { run(&setup, receiver).await }
        });
        assert_eq!(sent.await.unwrap(), ["10.122.81.7"]);
        phone.abort();
        assert_eq!(link.await.unwrap().unwrap(), Ended::Closed);
    }

    /// A link made before the change sends the new address, and one whose phone has
    /// connected since its 0x4301 is left alone.
    #[tokio::test]
    async fn a_link_is_ended_only_for_a_phone_still_on_its_way() {
        let (setup, sessions) = setup("readdressed-early", Duration::from_secs(5));
        let mut accessory = setup.accessory(LinkProfile::Bluetooth).unwrap();
        setup.set_access_point(moved(&setup));
        let (mut receiver, phone_end) = pipe();
        let (sent_tx, sent) = tokio::sync::oneshot::channel();
        let phone = tokio::spawn(phone_sent_to(phone_end, sent_tx));
        let link = drive(&mut accessory, &mut receiver, &setup, BLUETOOTH);
        tokio::pin!(link);
        let sent = tokio::select! {
            sent = sent => sent.unwrap(),
            ended = &mut link => panic!("{ended:?}"),
        };
        assert_eq!(sent, ["10.122.81.7"]);
        // The phone connected; then the host moved back to its first address.
        sessions.send_modify(|n| *n += 1);
        let first = AccessPoint {
            addresses: vec![IpAddr::from([10, 122, 81, 1])],
            ..setup.access_point.borrow().clone()
        };
        setup.set_access_point(first);
        tokio::select! {
            () = tokio::time::sleep(Duration::from_millis(300)) => {}
            ended = &mut link => panic!("{ended:?}"),
        }
        phone.abort();
        assert_eq!(link.await.unwrap(), Ended::Closed);
    }
}
