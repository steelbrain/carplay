//! Runs the iAP2 accessory on a transport: an RFCOMM connection the app pumps bytes through
//! before the phone joins Wi-Fi, or the CarPlay session's tunnel after.
//!
//! Adapted from `crates/carplay/src/iap2.rs`: the same accessory setup, start-session
//! watchdog and metadata, over byte channels instead of a BlueZ socket.

use std::net::IpAddr;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use anyhow::{Context as _, Result, bail};
use bytes::Bytes;
use carplay_airplay::info::ReceiverInfo;
use carplay_airplay::session::SessionHandle;
use carplay_iap2::accessory::{
    Accessory, AccessoryConfig, AccessoryEvent, AuthenticationState, DeviceWifiRequest,
    IdentificationState, LinkProfile, StartSessionInfo, WifiCredentials, WifiSecurity,
};
use carplay_iap2::shared_network::{Origin, SharedNetwork};
use carplay_mfi::Coprocessor;
use tokio::sync::{mpsc, watch};
use tracing::{debug, info, warn};

use crate::state::State;
use carplay_metadata::metadata::Metadata;
use carplay_metadata::reported::{self, Reported};

/// How long the phone gets to open the CarPlay session after being asked over Bluetooth
/// (it normally takes 1 to 5 s; see the Linux receiver for why it may need asking again).
const START_SESSION_WAIT: Duration = Duration::from_secs(20);

/// How long the phone gets, once the iAP2 link over Bluetooth is up, to accept
/// identification and finish authentication (under a second normally; see the Linux
/// receiver for the bound and for the iPhones that went quiet instead). It runs from the
/// link first coming up: a link the phone resets and brings up again does not get it afresh.
const BOOTSTRAP_WAIT: Duration = Duration::from_secs(15);

/// Transport label in logs.
const BLUETOOTH: &str = "Bluetooth";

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
    /// Where what the phone reports goes.
    metadata: Metadata,
    /// Now Playing, route guidance, calls and the rest, merged across updates and links.
    reported: Mutex<Reported>,
    /// Shared-network mode: the network last handed over, for later links.
    chosen: watch::Sender<Option<Chosen>>,
}

/// Shared-network mode: a network handed to the phone.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Chosen {
    wifi: WifiCredentials,
    /// The phone named it, or the user typed what was missing: later links hand it over
    /// without asking the phone, and live links waiting for a network get it.
    settled: bool,
    /// The phone gave it (its answer to 0x5700).
    from_phone: bool,
}

/// How an iAP2 connection over Bluetooth ended without an error.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Ended {
    /// The phone (or the app) closed it.
    Closed,
    /// The phone was asked to start CarPlay and did not within [`START_SESSION_WAIT`]; the
    /// app should drop the Bluetooth link so the next connection asks again.
    StartIgnored,
    /// The phone did not accept identification and authentication within
    /// [`BOOTSTRAP_WAIT`] of the link first coming up; the app should drop the Bluetooth
    /// link so the next connection starts over.
    BootstrapStalled,
}

/// Progress worth showing.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Note {
    /// The phone accepted the receiver's iAP2 identification.
    Identified,
    /// The phone accepted the MFi identity.
    Authenticated,
    /// The phone's name.
    DeviceName(String),
    /// The phone's Bluetooth address.
    DeviceBluetooth(String),
    /// The phone was handed the Wi-Fi network and asked to start CarPlay.
    StartSessionSent,
    /// Shared-network mode: the phone was asked for its Wi-Fi network (0x5700); iOS asks
    /// its user.
    PhoneWifiAsked,
    /// Shared-network mode: what came of asking (see [`crate::shared::device_outcome`]).
    PhoneWifi {
        /// `answered`, `declined`, `unavailable` or `timedOut`.
        outcome: &'static str,
        /// The SSID the phone named.
        ssid: Option<String>,
        /// Why that network is not used, if it is not.
        problem: Option<String>,
    },
    /// Shared-network mode: the network handed over, or why none qualifies (for the user).
    SharedNetwork(Result<SharedNetwork, String>),
}

/// The access point, as the accessory hands it to the phone.
#[derive(Debug, Clone)]
pub struct AccessPoint<'a> {
    /// SSID.
    pub ssid: &'a str,
    /// WPA2 passphrase.
    pub passphrase: &'a str,
    /// Channel; 0 when unknown.
    pub channel: u8,
    /// Security, as 0x4301 states it.
    pub security: WifiSecurity,
    /// The receiver's addresses on it.
    pub addresses: Vec<IpAddr>,
    /// Shared-network mode, with the name or the password unknown here: ask the phone, and
    /// let the accessory choose the network (`ssid` and `passphrase` are then unused).
    pub ask: Option<DeviceWifiRequest>,
}

impl Iap2Setup {
    /// Builds the accessory configuration from what the receiver advertises. `sessions`
    /// counts the CarPlay sessions the phone opens.
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        info: &ReceiverInfo,
        bluetooth_address: [u8; 6],
        access_point: AccessPoint<'_>,
        control_port: u16,
        coprocessor: Arc<dyn Coprocessor>,
        state: Arc<State>,
        sessions: watch::Receiver<u64>,
        metadata: Metadata,
    ) -> Result<Self> {
        let mut config = AccessoryConfig::new(
            info.name.clone(),
            info.model.clone(),
            info.manufacturer.clone(),
            info.device_id.to_string(),
            bluetooth_address,
        );
        if let Some(ask) = access_point.ask {
            config.ask_device_for_wifi = Some(ask);
        } else {
            config.wifi = Some(WifiCredentials {
                ssid: access_point.ssid.to_owned(),
                passphrase: access_point.passphrase.to_owned(),
                channel: access_point.channel,
                security: access_point.security,
            });
        }
        config.start_session = Some(StartSessionInfo {
            ip_addresses: access_point.addresses,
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
            metadata,
            reported: Mutex::default(),
            chosen: watch::channel(None).0,
        })
    }

    /// Shared-network mode: the user typed what the phone did not give. Later links hand
    /// this network over without asking, and a link waiting for a network gets it now.
    pub fn choose(&self, wifi: WifiCredentials) {
        self.chosen.send_replace(Some(Chosen {
            wifi,
            settled: true,
            from_phone: false,
        }));
    }

    /// Shared-network mode: the phone did not connect over the network it named. Forgets
    /// its answer, so the next link asks again (as the Linux receiver does); `true` if
    /// there was one.
    pub fn forget_phone_answer(&self) -> bool {
        self.chosen.send_if_modified(|chosen| {
            let forget = chosen.as_ref().is_some_and(|c| c.from_phone);
            if forget {
                *chosen = None;
            }
            forget
        })
    }

    /// Shared-network mode: the accessory chose a network; it is settled if the phone gave
    /// what was missing. A network the user typed stays, as it does in the accessory once
    /// set (its choice may have come before the typed network reached it).
    fn chosen_by_accessory(&self, network: &SharedNetwork) {
        let from_phone =
            network.ssid_origin == Origin::Device || network.passphrase_origin == Origin::Device;
        self.chosen.send_if_modified(|chosen| {
            if chosen.as_ref().is_some_and(|c| c.settled && !c.from_phone) {
                return false;
            }
            *chosen = Some(Chosen {
                wifi: network.wifi_credentials(),
                settled: from_phone,
                from_phone,
            });
            true
        });
    }

    /// Forgets what the phone reported (it went away) and removes it from the metadata.
    pub fn clear_reported(&self) {
        *self.reported.lock().unwrap_or_else(PoisonError::into_inner) = Reported::default();
        self.metadata.clear(reported::SECTIONS);
        self.metadata.clear_artwork();
    }

    /// The accessory for a new link, with the network chosen so far as `chosen` sees it.
    /// That value is marked seen, so a network chosen after it reaches the link through
    /// `chosen`: none chosen while the link starts is missed.
    fn accessory(
        &self,
        profile: LinkProfile,
        chosen: &mut watch::Receiver<Option<Chosen>>,
    ) -> Result<Accessory> {
        let mut config = self.config.clone();
        let current = chosen.borrow_and_update().clone();
        if let Some(chosen) = current {
            config.wifi = Some(chosen.wifi);
            if chosen.settled {
                config.ask_device_for_wifi = None;
            }
        }
        // Inside a CarPlay session the phone is on the network already; asking again would
        // only show its user the prompt a second time.
        if profile == LinkProfile::ZeroAck {
            config.ask_device_for_wifi = None;
        }
        Accessory::new(config, self.coprocessor.clone(), profile)
            .context("creating the iAP2 accessory")
    }
}

/// Byte transport under the accessory: received chunks arrive on a channel (`None` when the
/// peer closed), and writes go to a callback that never blocks.
struct Channel<W: Fn(Bytes)> {
    inbound: mpsc::UnboundedReceiver<Bytes>,
    write: W,
}

/// Serves one Bluetooth RFCOMM connection: bytes the app read arrive on `inbound` (the
/// sender is dropped when the socket closes) and bytes to write go to `write`. Returns when
/// the connection closes, the phone went quiet during the bootstrap, or it ignored the
/// request to start CarPlay.
pub async fn serve_bluetooth(
    inbound: mpsc::UnboundedReceiver<Bytes>,
    write: impl Fn(Bytes),
    setup: &Iap2Setup,
    note: impl Fn(Note),
) -> Result<Ended> {
    let mut chosen = setup.chosen.subscribe();
    let mut accessory = setup.accessory(LinkProfile::Bluetooth, &mut chosen)?;
    let mut transport = Channel { inbound, write };
    drive(
        &mut accessory,
        &mut transport,
        &mut chosen,
        setup,
        BLUETOOTH,
        &note,
    )
    .await
}

/// Serves the iAP2 link inside a CarPlay session until the tunnel closes.
pub async fn serve_tunnel(
    inbound: mpsc::UnboundedReceiver<Bytes>,
    handle: SessionHandle,
    setup: &Iap2Setup,
) -> Result<()> {
    let mut chosen = setup.chosen.subscribe();
    let mut accessory = setup.accessory(LinkProfile::ZeroAck, &mut chosen)?;
    let mut transport = Channel {
        inbound,
        write: move |data| handle.send_iap2(data),
    };
    drive(
        &mut accessory,
        &mut transport,
        &mut chosen,
        setup,
        "session",
        &|_| {},
    )
    .await
    .map(|_| ())
}

async fn drive<W: Fn(Bytes), N: Fn(Note)>(
    accessory: &mut Accessory,
    transport: &mut Channel<W>,
    // Shared-network mode: a network the user typed while this link waits for one.
    chosen: &mut watch::Receiver<Option<Chosen>>,
    setup: &Iap2Setup,
    over: &'static str,
    note: &N,
) -> Result<Ended> {
    accessory.start(Instant::now());
    // After asking the phone to start CarPlay over Bluetooth: when to check that it did,
    // and the session count at the time of asking.
    let mut start_check: Option<(Instant, u64)> = None;
    // Over Bluetooth, from the link first coming up until identification and authentication
    // are through: when to give up on the phone.
    let mut bootstrap_deadline: Option<Instant> = None;
    loop {
        while let Some(data) = accessory.poll_transmit(Instant::now()) {
            (transport.write)(data);
        }
        while let Some(event) = accessory.poll_event() {
            if over == BLUETOOTH && matches!(event, AccessoryEvent::LinkConnected(_)) {
                // Not again for a link the phone reset before the bootstrap was through.
                bootstrap_deadline.get_or_insert_with(|| Instant::now() + setup.bootstrap_wait);
            }
            if over == BLUETOOTH && matches!(event, AccessoryEvent::StartSessionSent) {
                start_check = Some((
                    Instant::now() + setup.start_session_wait,
                    *setup.sessions.borrow(),
                ));
            }
            on_event(event, setup, over, note)?;
        }
        if accessory.identification_state() == IdentificationState::Accepted
            && accessory.authentication_state() == AuthenticationState::Succeeded
        {
            bootstrap_deadline = None;
        }
        let deadline = accessory.poll_timeout();
        tokio::select! {
            received = transport.inbound.recv() => {
                let Some(data) = received else {
                    info!(over, "iAP2 connection closed");
                    return Ok(Ended::Closed);
                };
                accessory.handle_input(&data, Instant::now());
            }
            () = sleep_until(deadline) => accessory.handle_timeout(Instant::now()),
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
            Ok(()) = chosen.changed() => {
                // What the user typed, or what another link's phone named; this link's own
                // choice is not news to it.
                let settled = chosen
                    .borrow_and_update()
                    .as_ref()
                    .filter(|c| {
                        c.settled
                            && !(c.from_phone && accessory.config().wifi.as_ref() == Some(&c.wifi))
                    })
                    .map(|c| c.wifi.clone());
                if let Some(wifi) = settled
                    && let Err(err) = accessory.set_wifi_credentials(wifi)
                {
                    warn!(over, %err, "the network the user typed cannot be handed over");
                }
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
        }
    }
}

async fn sleep_until(deadline: Option<Instant>) {
    match deadline {
        Some(deadline) => tokio::time::sleep_until(tokio::time::Instant::from_std(deadline)).await,
        None => std::future::pending().await,
    }
}

fn on_event(
    event: AccessoryEvent,
    setup: &Iap2Setup,
    over: &'static str,
    note: &impl Fn(Note),
) -> Result<()> {
    let applied = setup
        .reported
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .apply(&event, &setup.metadata);
    if !applied {
        record_metadata(&setup.metadata, &event, over);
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
        AccessoryEvent::IdentificationAccepted => {
            info!(over, "iAP2 identification accepted");
            note(Note::Identified);
        }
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
            note(Note::Authenticated);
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
            if let Some(bluetooth) = bluetooth {
                if let Err(err) = setup.state.remember_phone(&bluetooth, None) {
                    warn!("{err:#}");
                }
                note(Note::DeviceBluetooth(bluetooth));
            }
        }
        AccessoryEvent::DeviceName(name) => {
            info!(over, name, "phone name");
            note(Note::DeviceName(name));
        }
        AccessoryEvent::CarPlayAvailability(availability) => {
            debug!(over, ?availability, "CarPlay availability");
        }
        AccessoryEvent::StartSessionSent => {
            info!(over, "asked the phone to start CarPlay");
            note(Note::StartSessionSent);
        }
        AccessoryEvent::DeviceWifiRequested => {
            info!(
                over,
                "asked the phone for its Wi-Fi network; iOS asks its user"
            );
            note(Note::PhoneWifiAsked);
        }
        AccessoryEvent::DeviceWifi(outcome) => {
            let (outcome, ssid, problem) = crate::shared::device_outcome(&outcome);
            info!(over, outcome, ?ssid, ?problem, "the phone's Wi-Fi network");
            note(Note::PhoneWifi {
                outcome,
                ssid,
                problem,
            });
        }
        AccessoryEvent::SharedNetwork(result) => {
            match &result {
                Ok(network) => {
                    info!(
                        over,
                        ssid = network.ssid,
                        ssid_from = crate::shared::origin(network.ssid_origin),
                        passphrase_from = crate::shared::origin(network.passphrase_origin),
                        "shared network chosen"
                    );
                    setup.chosen_by_accessory(network);
                }
                Err(err) => warn!(over, %err, "no shared network qualifies"),
            }
            note(Note::SharedNetwork(
                result.map_err(|err| crate::shared::capitalize(&err.to_string())),
            ));
        }
        AccessoryEvent::Error(err) => warn!(over, %err, "iAP2"),
        other => debug!(over, event = %reported::summary(&other), "iAP2 event"),
    }
    Ok(())
}

/// Passes what the phone reports over iAP2 to the metadata document: device details into
/// `device`, everything else into the event log as it was received.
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
pub(crate) mod tests {
    use super::*;
    use carplay_airplay::info::{DisplayInfo, SOURCE_VERSION, default_audio_formats};
    use carplay_iap2::control::wifi::{WifiInformation, WifiInformationStatus};
    use carplay_iap2::device::{Device, DeviceConfig};
    use std::sync::Mutex;

    pub(crate) fn receiver_info(state: &State) -> ReceiverInfo {
        let identity = state.accessory_identity();
        ReceiverInfo {
            device_id: "02:00:00:00:00:01".parse().unwrap(),
            pairing_id: identity.pairing_id().to_owned(),
            public_key: identity.public_key().to_bytes(),
            name: "Test Car".into(),
            model: "Android".into(),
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
        }
    }

    fn setup(name: &str, wait: Duration) -> (Iap2Setup, watch::Sender<u64>) {
        setup_asking(name, wait, None)
    }

    fn setup_asking(
        name: &str,
        wait: Duration,
        ask: Option<DeviceWifiRequest>,
    ) -> (Iap2Setup, watch::Sender<u64>) {
        let dir = crate::state::tests::temp_dir(name);
        let state = Arc::new(State::open(&dir).unwrap());
        let info = receiver_info(&state);
        let (sessions_started, sessions) = watch::channel(0);
        let mut setup = Iap2Setup::new(
            &info,
            [2, 0, 0, 0, 0, 2],
            AccessPoint {
                ssid: "DIRECT-ab-Test",
                passphrase: "correct horse",
                channel: 149,
                security: WifiSecurity::Wpa2Personal,
                addresses: vec![IpAddr::from([192, 168, 49, 1])],
                ask,
            },
            7000,
            Arc::new(carplay_mfi::testing::coprocessor()),
            state,
            sessions,
            Metadata::new(),
        )
        .unwrap();
        setup.start_session_wait = wait;
        (setup, sessions_started)
    }

    /// A simulated iPhone on the other end of the app's byte pump: whatever the accessory
    /// writes arrives on `from_accessory`, and what the phone sends goes to `to_accessory`
    /// in chunks of `chunk` bytes (as a socket read loop would deliver it). Once asked to
    /// start CarPlay it calls `on_start`, then hangs up after `linger`. `config` holds the
    /// simulated iPhone's settings, its answer to 0x5700 among them.
    async fn phone_with(
        config: DeviceConfig,
        mut from_accessory: mpsc::UnboundedReceiver<Bytes>,
        to_accessory: mpsc::UnboundedSender<Bytes>,
        chunk: usize,
        linger: Duration,
        on_start: impl FnOnce(),
    ) -> carplay_iap2::device::DeviceSummary {
        let mut device = Device::new(config);
        let mut on_start = Some(on_start);
        let mut hang_up: Option<Instant> = None;
        loop {
            while let Some(data) = device.poll_transmit(Instant::now()) {
                for piece in data.chunks(chunk) {
                    let _ = to_accessory.send(Bytes::copy_from_slice(piece));
                }
            }
            while device.poll_event().is_some() {}
            if hang_up.is_none() && device.summary().start_session.is_some() {
                if let Some(on_start) = on_start.take() {
                    on_start();
                }
                hang_up = Some(Instant::now() + linger);
            }
            tokio::select! {
                data = from_accessory.recv() => match data {
                    Some(data) => device.handle_input(&data, Instant::now()),
                    None => return device.summary().clone(),
                },
                () = sleep_until(device.poll_timeout()) => device.handle_timeout(Instant::now()),
                () = sleep_until(hang_up) => return device.summary().clone(),
            }
        }
    }

    async fn run(
        setup: &Iap2Setup,
        chunk: usize,
        linger: Duration,
        on_start: impl FnOnce() + Send + 'static,
    ) -> (Ended, carplay_iap2::device::DeviceSummary, Vec<Note>) {
        run_with(setup, DeviceConfig::default(), chunk, linger, on_start).await
    }

    async fn run_with(
        setup: &Iap2Setup,
        config: DeviceConfig,
        chunk: usize,
        linger: Duration,
        on_start: impl FnOnce() + Send + 'static,
    ) -> (Ended, carplay_iap2::device::DeviceSummary, Vec<Note>) {
        let (to_accessory, inbound) = mpsc::unbounded_channel();
        let (to_phone, from_accessory) = mpsc::unbounded_channel();
        let phone = tokio::spawn(phone_with(
            config,
            from_accessory,
            to_accessory,
            chunk,
            linger,
            on_start,
        ));
        let notes = Mutex::new(Vec::new());
        let ended = tokio::time::timeout(
            Duration::from_secs(10),
            serve_bluetooth(
                inbound,
                move |data| {
                    let _ = to_phone.send(data);
                },
                setup,
                |n| notes.lock().unwrap().push(n),
            ),
        )
        .await
        .expect("timed out")
        .unwrap();
        let summary = phone.await.unwrap();
        (ended, summary, notes.into_inner().unwrap())
    }

    #[tokio::test]
    async fn byte_pump_runs_the_bootstrap_in_small_chunks() {
        let (setup, sessions) = setup("pump", Duration::from_millis(300));
        let (ended, summary, notes) = run(&setup, 7, Duration::from_millis(900), move || {
            sessions.send_modify(|n| *n += 1);
        })
        .await;
        assert_eq!(ended, Ended::Closed);
        let wifi = summary.wifi.expect("the phone got the Wi-Fi network");
        assert_eq!(wifi.ssid, "DIRECT-ab-Test");
        assert!(notes.contains(&Note::Identified));
        assert!(notes.contains(&Note::Authenticated));
        assert!(notes.contains(&Note::StartSessionSent));
    }

    /// What the TV app sends on Ethernet with nothing typed: the phone is asked for both.
    fn ask_on_ethernet() -> DeviceWifiRequest {
        crate::shared::SharedRequest {
            transport: Some("Ethernet".into()),
            ..Default::default()
        }
        .device_wifi_request()
    }

    fn phone_answering(answer: WifiInformation) -> DeviceConfig {
        DeviceConfig {
            wifi_information: Some(answer),
            ..DeviceConfig::default()
        }
    }

    #[tokio::test]
    async fn the_phones_own_network_is_handed_back_and_kept() {
        let (setup, sessions) = setup_asking(
            "ask-answered",
            Duration::from_millis(300),
            Some(ask_on_ethernet()),
        );
        let answer = WifiInformation {
            status: WifiInformationStatus::Success,
            ssid: Some("Home".into()),
            passphrase: Some("phone password".into()),
            security_type: None,
            layout: None,
        };
        let started = sessions.clone();
        let (_, summary, notes) = run_with(
            &setup,
            phone_answering(answer.clone()),
            4096,
            Duration::from_millis(900),
            move || started.send_modify(|n| *n += 1),
        )
        .await;
        assert_eq!(summary.wifi_information_requests, 1);
        let wifi = summary.wifi.expect("the phone got a network");
        assert_eq!(
            (wifi.ssid.as_str(), wifi.passphrase.as_str()),
            ("Home", "phone password")
        );
        assert!(notes.contains(&Note::PhoneWifiAsked));
        assert!(notes.contains(&Note::PhoneWifi {
            outcome: "answered",
            ssid: Some("Home".into()),
            problem: None,
        }));
        let chosen = notes.iter().find_map(|n| match n {
            Note::SharedNetwork(Ok(network)) => Some(network),
            _ => None,
        });
        let chosen = chosen.expect("a network was chosen");
        assert_eq!(
            (chosen.ssid_origin, chosen.passphrase_origin),
            (Origin::Device, Origin::Device)
        );

        // The next connection hands the same network over without asking again (iOS would
        // show its user the prompt again).
        let started = sessions.clone();
        let (_, summary, notes) = run_with(
            &setup,
            phone_answering(answer.clone()),
            4096,
            Duration::from_millis(900),
            move || started.send_modify(|n| *n += 1),
        )
        .await;
        assert_eq!(summary.wifi_information_requests, 0);
        assert_eq!(summary.wifi.expect("the phone got a network").ssid, "Home");
        assert!(!notes.contains(&Note::PhoneWifiAsked));

        // It did not connect over that network: the answer is forgotten and the next
        // connection asks again. A network the user typed is not forgotten.
        assert!(setup.forget_phone_answer());
        assert!(!setup.forget_phone_answer());
        let started = sessions.clone();
        let (_, summary, _) = run_with(
            &setup,
            phone_answering(answer),
            4096,
            Duration::from_millis(900),
            move || started.send_modify(|n| *n += 1),
        )
        .await;
        assert_eq!(summary.wifi_information_requests, 1);
        setup.choose(WifiCredentials {
            ssid: "Home".into(),
            passphrase: "typed password".into(),
            channel: 0,
            security: WifiSecurity::Wpa2Personal,
        });
        assert!(!setup.forget_phone_answer());
    }

    #[tokio::test]
    async fn after_a_refusal_the_password_the_user_typed_is_handed_over() {
        // Wi-Fi with the name shown and the password not: a refusal goes on without it.
        let ask = crate::shared::SharedRequest {
            host_ssid: Some("Home".into()),
            host_channel: Some(36),
            host_security: Some(2),
            transport: Some("Wi-Fi".into()),
            ..Default::default()
        }
        .device_wifi_request();
        let (setup, sessions) = setup_asking("ask-declined", Duration::from_millis(300), Some(ask));
        let declined = phone_answering(WifiInformation::status_only(
            WifiInformationStatus::UserDeclined,
        ));
        let started = sessions.clone();
        let (_, summary, notes) = run_with(
            &setup,
            declined.clone(),
            4096,
            Duration::from_millis(900),
            move || started.send_modify(|n| *n += 1),
        )
        .await;
        assert!(notes.contains(&Note::PhoneWifi {
            outcome: "declined",
            ssid: None,
            problem: None,
        }));
        let wifi = summary.wifi.expect("the phone got a network");
        assert_eq!((wifi.ssid.as_str(), wifi.passphrase.as_str()), ("Home", ""));

        // The user typed the password after the refusal: no more asking.
        setup.choose(WifiCredentials {
            ssid: "Home".into(),
            passphrase: "typed password".into(),
            channel: 36,
            security: WifiSecurity::Wpa2Personal,
        });
        let (_, summary, _) = run_with(
            &setup,
            declined,
            4096,
            Duration::from_millis(900),
            move || sessions.send_modify(|n| *n += 1),
        )
        .await;
        assert_eq!(summary.wifi_information_requests, 0);
        assert_eq!(summary.wifi.unwrap().passphrase, "typed password");
    }

    fn typed() -> WifiCredentials {
        WifiCredentials {
            ssid: "Home".into(),
            passphrase: "typed password".into(),
            channel: 0,
            security: WifiSecurity::Wpa2Personal,
        }
    }

    /// When a session ends (`clear_reported`, the runtime's only clearing of these), what
    /// its phone reported goes from the metadata: Now Playing, navigation and calls.
    #[test]
    fn a_session_end_clears_what_the_phone_reported() {
        let (setup, _sessions) = setup("cleared", Duration::from_millis(300));
        let snapshot = setup.metadata.subscribe();
        for section in ["nowPlaying", "navigation", "calls"] {
            setup
                .metadata
                .set(section, serde_json::json!({ "from": "the phone" }));
        }
        setup
            .metadata
            .set("receiver", serde_json::json!({ "name": "Car" }));
        setup.clear_reported();
        let doc: serde_json::Value = serde_json::from_str(&snapshot.borrow()).unwrap();
        for section in ["nowPlaying", "navigation", "calls"] {
            assert!(doc.get(section).is_none(), "{section}: {doc}");
        }
        assert_eq!(doc["receiver"]["name"], "Car");
    }

    /// The network the accessory chooses does not replace one the user typed (the
    /// accessory itself keeps a network the app set): later links still hand it over
    /// without asking the phone.
    #[test]
    fn a_typed_network_is_not_replaced_by_the_accessorys_choice() {
        let (setup, _sessions) = setup_asking(
            "typed-kept",
            Duration::from_millis(300),
            Some(ask_on_ethernet()),
        );
        setup.choose(typed());
        let typed_chosen = Some(Chosen {
            wifi: typed(),
            settled: true,
            from_phone: false,
        });
        for (ssid_origin, passphrase_origin, passphrase) in [
            (Origin::Host, Origin::Unknown, ""),
            (Origin::Device, Origin::Device, "phone password"),
        ] {
            setup.chosen_by_accessory(&SharedNetwork {
                ssid: "Home".into(),
                passphrase: passphrase.into(),
                security: WifiSecurity::Wpa2Personal,
                channel: 0,
                ssid_origin,
                passphrase_origin,
            });
            assert_eq!(*setup.chosen.borrow(), typed_chosen);
        }
        assert!(!setup.forget_phone_answer());
        assert_eq!(*setup.chosen.borrow(), typed_chosen);
    }

    /// The user types the network just as a link starts (the app's thread and the link's
    /// run apart): the link's accessory has it, or the link is told of it; never neither,
    /// which left that link asking the phone and handing over the host's network.
    #[test]
    fn a_network_typed_as_a_link_starts_reaches_it() {
        let (setup, _sessions) = setup_asking(
            "typed-start",
            Duration::from_millis(300),
            Some(ask_on_ethernet()),
        );
        // Typed after the link subscribed, before its accessory was built: the accessory
        // has it and asks the phone nothing, and it is not news to the link.
        let mut chosen = setup.chosen.subscribe();
        setup.choose(typed());
        let accessory = setup
            .accessory(LinkProfile::Bluetooth, &mut chosen)
            .unwrap();
        assert_eq!(accessory.config().wifi, Some(typed()));
        assert!(accessory.config().ask_device_for_wifi.is_none());
        assert!(!chosen.has_changed().unwrap());
        // Typed after the accessory was built: the link is told.
        setup.choose(WifiCredentials {
            passphrase: "typed again".into(),
            ..typed()
        });
        assert!(chosen.has_changed().unwrap());
    }

    /// On Wi-Fi with the password unknown, the user types it while the link is handling one
    /// of the phone's messages and waiting for the phone's answer: the link hands it over,
    /// not the host's network without a password once the wait ends (the phone never
    /// answers 0x5700), and the next link does too, without asking.
    #[tokio::test]
    async fn a_network_typed_while_the_link_is_busy_reaches_it() {
        let mut ask = crate::shared::SharedRequest {
            host_ssid: Some("Home".into()),
            host_channel: Some(36),
            host_security: Some(2),
            transport: Some("Wi-Fi".into()),
            ..Default::default()
        }
        .device_wifi_request();
        ask.wait = Duration::from_millis(200);
        let (setup, sessions) = setup_asking("typed-busy", Duration::from_millis(300), Some(ask));
        let (to_accessory, inbound) = mpsc::unbounded_channel();
        let (to_phone, from_accessory) = mpsc::unbounded_channel();
        let started = sessions.clone();
        let phone = tokio::spawn(phone_with(
            DeviceConfig::default(),
            from_accessory,
            to_accessory,
            4096,
            Duration::from_millis(900),
            move || started.send_modify(|n| *n += 1),
        ));
        let ended = tokio::time::timeout(
            Duration::from_secs(10),
            serve_bluetooth(
                inbound,
                move |data| {
                    let _ = to_phone.send(data);
                },
                &setup,
                |note| {
                    // Typed just as the link reports asking the phone.
                    if note == Note::PhoneWifiAsked {
                        setup.choose(typed());
                    }
                },
            ),
        )
        .await
        .expect("timed out")
        .unwrap();
        assert_eq!(ended, Ended::Closed);
        let summary = phone.await.unwrap();
        assert_eq!(summary.wifi_information_requests, 1);
        let wifi = summary.wifi.expect("the phone got a network");
        assert_eq!(
            (wifi.ssid.as_str(), wifi.passphrase.as_str()),
            ("Home", "typed password")
        );
        let (_, summary, _) = run(&setup, 4096, Duration::from_millis(900), move || {
            sessions.send_modify(|n| *n += 1);
        })
        .await;
        assert_eq!(summary.wifi_information_requests, 0);
        assert_eq!(summary.wifi.unwrap().passphrase, "typed password");
    }

    #[tokio::test]
    async fn a_phone_that_ignores_start_session_is_dropped() {
        let (setup, _sessions) = setup("ignored", Duration::from_millis(300));
        let (ended, _, _) = run(&setup, 4096, Duration::from_secs(30), || {}).await;
        assert_eq!(ended, Ended::StartIgnored);
    }

    /// The phone acknowledges the certificate and goes quiet (seen on real iPhones): the
    /// link is given up once the bootstrap wait runs out. One that gets through the
    /// bootstrap is not held to it.
    #[tokio::test]
    async fn a_phone_that_goes_quiet_during_the_bootstrap_is_dropped() {
        let (mut setup, sessions) = setup("stalled", Duration::from_millis(600));
        setup.bootstrap_wait = Duration::from_millis(300);
        let stalling = DeviceConfig {
            stall_after_certificate: true,
            ..DeviceConfig::default()
        };
        let asked = Instant::now();
        let (ended, summary, notes) =
            run_with(&setup, stalling, 4096, Duration::from_secs(30), || {}).await;
        assert_eq!(ended, Ended::BootstrapStalled);
        assert!(asked.elapsed() >= setup.bootstrap_wait);
        assert!(summary.certificate.is_some());
        assert!(notes.contains(&Note::Identified));
        assert!(!notes.contains(&Note::Authenticated));
        let (ended, _, _) = run(&setup, 4096, Duration::from_millis(900), move || {
            sessions.send_modify(|n| *n += 1);
        })
        .await;
        assert_eq!(ended, Ended::Closed);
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
        let (to_accessory, inbound) = mpsc::unbounded_channel();
        let (to_phone, mut from_accessory) = mpsc::unbounded_channel::<Bytes>();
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
                    let _ = to_accessory.send(data);
                }
                while device.poll_event().is_some() {}
                tokio::select! {
                    data = from_accessory.recv() => match data {
                        Some(data) => device.handle_input(&data, Instant::now()),
                        None => return,
                    },
                    () = sleep_until(device.poll_timeout()) => device.handle_timeout(Instant::now()),
                    _ = reset.tick() => {
                        let _ = to_accessory.send(rst.clone());
                    }
                }
            }
        });
        let started = Instant::now();
        let ended = tokio::time::timeout(
            Duration::from_secs(10),
            serve_bluetooth(
                inbound,
                move |data| {
                    let _ = to_phone.send(data);
                },
                &setup,
                |_| {},
            ),
        )
        .await
        .expect("timed out")
        .unwrap();
        assert_eq!(ended, Ended::BootstrapStalled);
        assert!(started.elapsed() < Duration::from_secs(3));
        phone.abort();
    }
}
