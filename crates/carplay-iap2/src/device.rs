//! A simulated Apple device (the iPhone side) for tests and the simulator.
//!
//! [`Device`] has the same sans-IO shape as [`Link`] and drives the bootstrap the way
//! current iOS is reported to:
//!
//! 1. link synchronization as the device role, announcing a window of 127 and 65535-byte
//!    packets and echoing the accessory's timers;
//! 2. StartIdentification (0x1D00), then checks the IdentificationInformation (0x1D01) and
//!    answers 0x1D02 or 0x1D03;
//! 3. RequestAuthenticationCertificate (0xAA00), a random 32-byte challenge (0xAA02), and
//!    verification of the 0xAA03 signature against the public key in the 0xAA01
//!    certificate (ECDSA P-256, the challenge taken as the prehash), then 0xAA05 or 0xAA04;
//! 4. RequestAccessoryWiFiConfigurationInformation (0x5702), then after 0x5703 the device
//!    notifications (0x4E09-0x4E0C, 0x4E0D, 0x4E0E) and CarPlayAvailability (0x4300).
//!
//! Steps 2 and 3 can run in either order ([`DeviceConfig::authenticate_first`]). Like the
//! real device is reported to, it only sends messages the accessory declared in its
//! "messages received" list. [`Device::summary`] records what the accessory delivered.
//!
//! RequestWiFiInformation (0x5700), the shared-network mode's question for the device's
//! own network, gets [`DeviceConfig::wifi_information`] at once or after
//! [`DeviceConfig::wifi_information_delay`] (a user slow to answer iOS's prompt), or no
//! answer at all (a user who never answers it).
//!
//! It also answers the metadata subscriptions: StartNowPlayingUpdates (0x5000) with the
//! configured [`DeviceConfig::now_playing`] updates cut down to the requested attributes,
//! followed by the artwork on the accessory's file transfer session (Setup, then the data
//! once the accessory answers Start); StartRouteGuidanceUpdates (0x5200) with route,
//! maneuver and lane guidance updates addressed to the requested components; and the call
//! state (0x4154), communications (0x4157) and power (0xAE00) subscriptions with their
//! updates.
//!
//! Driving an accessory against it, with a simulated clock:
//!
//! ```
//! use std::sync::Arc;
//! use std::time::Instant;
//!
//! use carplay_iap2::accessory::{
//!     Accessory, AccessoryConfig, LinkProfile, WifiCredentials, WifiSecurity,
//! };
//! use carplay_iap2::device::{Device, DeviceConfig};
//!
//! let mut config = AccessoryConfig::new("Car", "HU-1", "Example", "SN-1", [2, 0, 0, 1, 2, 3]);
//! config.wifi = Some(WifiCredentials {
//!     ssid: "CarAP".into(),
//!     passphrase: "secret12".into(),
//!     channel: 36,
//!     security: WifiSecurity::Wpa2Personal,
//! });
//! let coprocessor = Arc::new(carplay_mfi::testing::coprocessor());
//! let mut accessory = Accessory::new(config, coprocessor, LinkProfile::Bluetooth)?;
//! let mut device = Device::new(DeviceConfig::default());
//!
//! let mut now = Instant::now();
//! accessory.start(now);
//! loop {
//!     let mut idle = true;
//!     while let Some(bytes) = accessory.poll_transmit(now) {
//!         idle = false;
//!         device.handle_input(&bytes, now);
//!     }
//!     while let Some(bytes) = device.poll_transmit(now) {
//!         idle = false;
//!         accessory.handle_input(&bytes, now);
//!     }
//!     if idle {
//!         let next = [accessory.poll_timeout(), device.poll_timeout()];
//!         let Some(deadline) = next.into_iter().flatten().min() else {
//!             break;
//!         };
//!         now = deadline;
//!         accessory.handle_timeout(now);
//!         device.handle_timeout(now);
//!     }
//! }
//! let summary = device.summary();
//! assert!(summary.bootstrap_complete());
//! assert_eq!(summary.authenticated, Some(true));
//! assert_eq!(summary.wifi.as_ref().map(|wifi| wifi.ssid.as_str()), Some("CarAP"));
//! # Ok::<(), carplay_iap2::accessory::ConfigError>(())
//! ```

use std::collections::VecDeque;
use std::time::{Duration, Instant};

use bytes::Bytes;
use p256::ecdsa::signature::hazmat::PrehashVerifier;
use p256::ecdsa::{Signature, VerifyingKey};
use rand_core::{OsRng, RngCore};
use tracing::{debug, warn};

use crate::control::authentication::{
    AuthenticationCertificate, AuthenticationChallenge, AuthenticationResponse,
};
use crate::control::calls::{
    CallDirection, CallService, CallStateUpdate, CallStatus, CommunicationsUpdate,
};
use crate::control::carplay::{CarPlayAvailability, CarPlayStartSession, TransportAvailability};
use crate::control::identification::{IdentificationInformation, IdentificationRejected};
use crate::control::ids::{identification as ident_param, msg};
use crate::control::notifications::{
    DeviceInformationUpdate, DeviceLanguageUpdate, DeviceTimeUpdate, DeviceTransportIdentifiers,
    DeviceUuidUpdate, WirelessCarPlayUpdate,
};
use crate::control::now_playing::{
    MediaItemAttributes, NowPlayingUpdate, PlaybackAttributes, PlaybackStatus, RepeatMode,
    ShuffleMode, StartNowPlayingUpdates,
};
use crate::control::power::PowerUpdate;
use crate::control::route_guidance::{
    DistanceUnits, DrivingSide, JunctionType, LaneGuidanceInformation, LaneInformation,
    ManeuverState, ManeuverType, RouteGuidanceManeuverUpdate, RouteGuidanceState,
    RouteGuidanceUpdate, StartRouteGuidanceUpdates,
};
use crate::control::subscription::AttributeSubscription;
use crate::control::wifi::{AccessoryWifiConfiguration, WifiInformation};
use crate::control::{Message, MessageError, Param, Reassembler, split_for_link};
use crate::file_transfer::{
    DATAGRAM_HEADER_LEN, Datagram, DatagramKind, FileType, Setup, data_datagrams,
};
use crate::link::{
    CONTROL_SESSION_ID, LINK_VERSION, Link, LinkConfig, LinkEvent, LinkFailure, LinkState,
    SessionDescriptor, SyncParams,
};

/// A 4x4-pixel PNG, the simulated device's default Now Playing artwork.
pub const SAMPLE_ARTWORK: [u8; 104] = [
    0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a, 0x00, 0x00, 0x00, 0x0d, 0x49, 0x48, 0x44, 0x52,
    0x00, 0x00, 0x00, 0x04, 0x00, 0x00, 0x00, 0x04, 0x08, 0x02, 0x00, 0x00, 0x00, 0x26, 0x93, 0x09,
    0x29, 0x00, 0x00, 0x00, 0x2f, 0x49, 0x44, 0x41, 0x54, 0x78, 0xda, 0x0d, 0xc7, 0x41, 0x01, 0x00,
    0x20, 0x08, 0x04, 0x30, 0xa3, 0x18, 0x85, 0x08, 0x44, 0x20, 0xca, 0x45, 0x59, 0x04, 0x22, 0xea,
    0x7e, 0x3b, 0xb7, 0x74, 0x49, 0xd9, 0x72, 0xee, 0xe8, 0x91, 0xb1, 0xf3, 0x13, 0x1d, 0x89, 0xcd,
    0x0f, 0x4d, 0x58, 0x1e, 0x34, 0x12, 0x17, 0x81, 0x4a, 0x9c, 0x96, 0xcc, 0x00, 0x00, 0x00, 0x00,
    0x49, 0x45, 0x4e, 0x44, 0xae, 0x42, 0x60, 0x82,
];

/// How the simulated device behaves.
#[derive(Debug, Clone)]
pub struct DeviceConfig {
    /// Run authentication before identification (older iOS) instead of after.
    pub authenticate_first: bool,
    /// The authentication challenge. [`DeviceConfig::default`] draws it at random.
    pub challenge: [u8; 32],
    /// Initial link sequence number.
    pub initial_seq: u8,
    /// Receive limits announced in SYN+ACK (timers and sessions are echoed).
    pub link_params: SyncParams,
    /// Reject the first identification that contains any of these 0x1D01 parameters,
    /// naming them in 0x1D03.
    pub reject_params_once: Vec<u16>,
    /// DeviceInformationUpdate (0x4E09) name.
    pub name: String,
    /// DeviceLanguageUpdate (0x4E0A) language.
    pub language: String,
    /// DeviceTimeUpdate (0x4E0B).
    pub time: DeviceTimeUpdate,
    /// DeviceUUIDUpdate (0x4E0C) UUID.
    pub uuid: String,
    /// The device's Bluetooth identifier (0x4E0E and 0x4300).
    pub bluetooth_identifier: String,
    /// The device's USB identifier (0x4E0E).
    pub usb_identifier: String,
    /// NowPlayingUpdate (0x5001) messages sent after StartNowPlayingUpdates (0x5000), each
    /// cut down to the requested attributes. When artwork goes out, the first one's media
    /// item names its transfer.
    pub now_playing: Vec<NowPlayingUpdate>,
    /// Now Playing artwork, sent on the accessory's file transfer session when it requested
    /// the artwork attribute (26) and declared that session. `None` sends none.
    pub artwork: Option<Bytes>,
    /// Transfer identifier of the artwork.
    pub artwork_transfer_id: u8,
    /// Most artwork bytes per data datagram (the accessory's packet limit also applies).
    pub artwork_chunk_len: usize,
    /// RouteGuidanceUpdate (0x5201) messages sent after StartRouteGuidanceUpdates (0x5200),
    /// addressed to the requested components.
    pub route_guidance: Vec<RouteGuidanceUpdate>,
    /// RouteGuidanceManeuverUpdate (0x5202) messages sent after the route updates.
    pub maneuvers: Vec<RouteGuidanceManeuverUpdate>,
    /// LaneGuidanceInformation (0x5204) messages sent after the maneuvers.
    pub lane_guidance: Vec<LaneGuidanceInformation>,
    /// CallStateUpdate (0x4155) messages sent after StartCallStateUpdates (0x4154).
    pub call_states: Vec<CallStateUpdate>,
    /// CommunicationsUpdate (0x4158) messages sent after StartCommunicationsUpdates
    /// (0x4157).
    pub communications: Vec<CommunicationsUpdate>,
    /// PowerUpdate (0xAE01) messages sent after StartPowerUpdates (0xAE00).
    pub power: Vec<PowerUpdate>,
    /// The answer to RequestWiFiInformation (0x5700), WiFiInformation (0x5701), sent in
    /// its [`WifiInformation::layout`]. `None` (the default) never answers.
    pub wifi_information: Option<WifiInformation>,
    /// How long after 0x5700 [`DeviceConfig::wifi_information`] goes out; zero (the
    /// default) answers at once.
    pub wifi_information_delay: Duration,
    /// Go quiet once the accessory's certificate (0xAA01) arrives: no challenge and nothing
    /// after it, while the link stays up. Real iPhones have stalled like this on reconnects.
    pub stall_after_certificate: bool,
}

impl Default for DeviceConfig {
    fn default() -> Self {
        let mut challenge = [0u8; 32];
        OsRng.fill_bytes(&mut challenge);
        let mut seq = [0u8; 1];
        OsRng.fill_bytes(&mut seq);
        Self {
            authenticate_first: false,
            challenge,
            initial_seq: seq[0],
            link_params: SyncParams {
                version: LINK_VERSION,
                max_outstanding_packets: 127,
                max_packet_len: u16::MAX,
                retransmit_timeout_ms: 0,
                cumulative_ack_timeout_ms: 0,
                max_retransmissions: 0,
                max_cumulative_acks: 0,
                sessions: Vec::new(),
            },
            reject_params_once: Vec::new(),
            name: "Simulated iPhone".into(),
            language: "en".into(),
            time: DeviceTimeUpdate {
                seconds: Some(1_700_000_000),
                time_zone_offset_minutes: Some(0),
                daylight_saving_offset_minutes: Some(0),
            },
            uuid: "00000000-0000-0000-0000-000000000001".into(),
            bluetooth_identifier: "AA:BB:CC:DD:EE:01".into(),
            usb_identifier: "00000000-0000000000000000".into(),
            now_playing: vec![sample_now_playing()],
            artwork: Some(Bytes::from_static(&SAMPLE_ARTWORK)),
            artwork_transfer_id: 1,
            artwork_chunk_len: 4096,
            route_guidance: vec![sample_route_guidance()],
            maneuvers: sample_maneuvers(),
            lane_guidance: vec![sample_lane_guidance()],
            call_states: vec![CallStateUpdate {
                remote_id: Some("+15555550100".into()),
                display_name: Some("Alex".into()),
                status: Some(CallStatus::Ringing),
                direction: Some(CallDirection::Incoming),
                call_uuid: Some("00000000-0000-0000-0000-0000000000C1".into()),
                label: Some("mobile".into()),
                service: Some(CallService::Telephony),
                is_conferenced: Some(false),
                ..CallStateUpdate::default()
            }],
            communications: vec![CommunicationsUpdate {
                signal_strength: Some(4),
                airplane_mode_status: Some(false),
                carrier_name: Some("Carrier".into()),
                cellular_supported: Some(true),
                telephony_enabled: Some(true),
                current_call_count: Some(1),
                new_voicemail_count: Some(0),
                initiate_call_available: Some(true),
                ..CommunicationsUpdate::default()
            }],
            power: vec![PowerUpdate {
                is_external_charger_connected: Some(false),
                battery_charge_level: Some(87),
                ..PowerUpdate::default()
            }],
            wifi_information: None,
            wifi_information_delay: Duration::ZERO,
            stall_after_certificate: false,
        }
    }
}

/// The default Now Playing update: a song playing in the Music app.
pub fn sample_now_playing() -> NowPlayingUpdate {
    NowPlayingUpdate {
        media_item: Some(MediaItemAttributes {
            persistent_identifier: Some(0x0123_4567_89AB_CDEF),
            title: Some("Simulated Song".into()),
            duration_ms: Some(215_000),
            album_title: Some("Simulated Album".into()),
            album_track_number: Some(3),
            album_track_count: Some(12),
            artist: Some("Simulated Artist".into()),
            genre: Some("Pop".into()),
            ..MediaItemAttributes::default()
        }),
        playback: Some(PlaybackAttributes {
            status: Some(PlaybackStatus::Playing),
            elapsed_time_ms: Some(42_000),
            queue_index: Some(2),
            queue_count: Some(12),
            shuffle_mode: Some(ShuffleMode::Off),
            repeat_mode: Some(RepeatMode::Off),
            app_name: Some("Music".into()),
            app_bundle_identifier: Some("com.apple.Music".into()),
            ..PlaybackAttributes::default()
        }),
        other: Vec::new(),
    }
}

/// The default route guidance update: an active route with two maneuvers and one lane
/// guidance entry. The device fills in the component identifiers.
pub fn sample_route_guidance() -> RouteGuidanceUpdate {
    RouteGuidanceUpdate {
        state: Some(RouteGuidanceState::Active),
        maneuver_state: Some(ManeuverState::Continue),
        current_road_name: Some("Main Street".into()),
        destination_name: Some("Example Destination".into()),
        estimated_time_of_arrival: Some(1_700_001_800),
        time_remaining_to_destination: Some(1_800),
        distance_remaining: Some(12_000),
        distance_remaining_display: Some("12".into()),
        distance_remaining_units: Some(DistanceUnits::Kilometers),
        distance_to_next_maneuver: Some(400),
        distance_to_next_maneuver_display: Some("400".into()),
        distance_to_next_maneuver_units: Some(DistanceUnits::Meters),
        current_maneuver_list: Some(vec![0, 1]),
        maneuver_count: Some(2),
        visible_in_app: Some(true),
        lane_guidance_index: Some(0),
        lane_guidance_total_count: Some(1),
        lane_guidance_showing: Some(true),
        source_name: Some("Maps".into()),
        source_supports_route_guidance: Some(true),
        destination_time_zone_offset_minutes: Some(0),
        ..RouteGuidanceUpdate::default()
    }
}

/// The default maneuvers: a left turn, then arrival.
pub fn sample_maneuvers() -> Vec<RouteGuidanceManeuverUpdate> {
    vec![
        RouteGuidanceManeuverUpdate {
            index: Some(0),
            description: Some("Turn left onto Second Street".into()),
            maneuver_type: Some(ManeuverType::Left),
            after_maneuver_road_name: Some("Second Street".into()),
            distance_between_maneuver: Some(400),
            distance_between_maneuver_display: Some("400".into()),
            distance_between_maneuver_units: Some(DistanceUnits::Meters),
            driving_side: Some(DrivingSide::RightHand),
            junction_type: Some(JunctionType::Intersection),
            junction_element_angles: vec![-90, 0, 90],
            junction_element_exit_angle: Some(-90),
            linked_lane_guidance_information: Some(0),
            ..RouteGuidanceManeuverUpdate::default()
        },
        RouteGuidanceManeuverUpdate {
            index: Some(1),
            description: Some("Arrive at Example Destination".into()),
            maneuver_type: Some(ManeuverType::Arrive),
            distance_between_maneuver: Some(11_600),
            distance_between_maneuver_display: Some("11.6".into()),
            distance_between_maneuver_units: Some(DistanceUnits::Kilometers),
            ..RouteGuidanceManeuverUpdate::default()
        },
    ]
}

/// The default lane guidance: two lanes, the left one for the turn.
pub fn sample_lane_guidance() -> LaneGuidanceInformation {
    LaneGuidanceInformation {
        index: Some(0),
        lanes: vec![
            LaneInformation {
                position: Some(0),
                status: Some(2),
                directions: vec![-90],
                highlight_direction: Some(-90),
                ..LaneInformation::default()
            },
            LaneInformation {
                position: Some(1),
                status: Some(0),
                directions: vec![0],
                ..LaneInformation::default()
            },
        ],
        description: Some("Use the left lane".into()),
        ..LaneGuidanceInformation::default()
    }
}

/// What the accessory delivered, for assertions.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct DeviceSummary {
    /// The link came up.
    pub link_connected: bool,
    /// The accessory's link parameters (its SYN).
    pub accessory_link_params: Option<SyncParams>,
    /// The last IdentificationInformation received.
    pub identification: Option<IdentificationInformation>,
    /// IdentificationInformation messages received.
    pub identification_attempts: u32,
    /// Parameter IDs named in each 0x1D03 sent.
    pub identification_rejections: Vec<Vec<u16>>,
    /// Identification was accepted (0x1D02 sent).
    pub identification_accepted: bool,
    /// The certificate from 0xAA01, verbatim.
    pub certificate: Option<Bytes>,
    /// The challenge sent in 0xAA02.
    pub challenge: Option<[u8; 32]>,
    /// `Some(true)` once the 0xAA03 signature verified, `Some(false)` if it did not.
    pub authenticated: Option<bool>,
    /// The last access point received (0x5703).
    pub wifi: Option<AccessoryWifiConfiguration>,
    /// 0x5703 messages received.
    pub wifi_messages: u32,
    /// RequestWiFiInformation (0x5700) messages received.
    pub wifi_information_requests: u32,
    /// The CarPlayStartSession received (0x4301).
    pub start_session: Option<CarPlayStartSession>,
    /// The StartNowPlayingUpdates received (0x5000).
    pub now_playing_request: Option<StartNowPlayingUpdates>,
    /// The StartRouteGuidanceUpdates received (0x5200).
    pub route_guidance_request: Option<StartRouteGuidanceUpdates>,
    /// The call state, communications and power subscriptions received (0x4154, 0x4157,
    /// 0xAE00).
    pub attribute_subscriptions: Vec<AttributeSubscription>,
    /// Stop messages received (0x5002, 0x5203, 0x4156, 0x4159, 0xAE02).
    pub stopped: Vec<u16>,
    /// Update message IDs sent to the accessory, in order.
    pub updates_sent: Vec<u16>,
    /// How the accessory ended the artwork transfer.
    pub artwork_result: Option<FileTransferResult>,
    /// Every control message ID received from the accessory, in order.
    pub received: Vec<u16>,
    /// Protocol problems found in what the accessory sent.
    pub problems: Vec<String>,
}

impl DeviceSummary {
    /// Identification accepted, the signature verified, and the access point delivered.
    pub fn bootstrap_complete(&self) -> bool {
        self.identification_accepted && self.authenticated == Some(true) && self.wifi.is_some()
    }
}

/// How the accessory ended a file transfer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FileTransferResult {
    /// Success datagram.
    Success,
    /// Failure datagram.
    Failure,
    /// Cancel datagram.
    Cancelled,
}

/// Something the simulated device observed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DeviceEvent {
    /// The link came up.
    LinkConnected,
    /// The link failed.
    LinkFailed(LinkFailure),
    /// Identification was accepted.
    IdentificationAccepted,
    /// Identification was rejected, naming these parameters.
    IdentificationRejected(Vec<u16>),
    /// The authentication response was checked.
    AuthenticationVerified(bool),
    /// The accessory sent its access point.
    WifiCredentials(AccessoryWifiConfiguration),
    /// The accessory sent CarPlayStartSession.
    StartSession(CarPlayStartSession),
    /// The accessory subscribed to updates (the Start message's ID).
    Subscribed(u16),
    /// The accessory ended a file transfer.
    FileTransferFinished {
        /// Transfer identifier.
        transfer_id: u8,
        /// How.
        result: FileTransferResult,
    },
    /// The accessory sent something wrong.
    Problem(String),
}

/// The simulated device. See the module docs.
#[derive(Debug)]
pub struct Device {
    config: DeviceConfig,
    link: Link,
    control_session: u8,
    /// The file transfer session the accessory declared, if any.
    file_transfer_session: Option<SessionDescriptor>,
    /// The artwork offered (Setup sent) and not finished yet.
    artwork_pending: Option<(u8, Bytes)>,
    reassembler: Reassembler,
    accessory_key: Option<VerifyingKey>,
    rejected_once: bool,
    wifi_requested: bool,
    notified: bool,
    /// When to send the delayed answer to 0x5700.
    wifi_information_due: Option<Instant>,
    /// The time given to the latest call, for timers started while handling input.
    now: Option<Instant>,
    summary: DeviceSummary,
    events: VecDeque<DeviceEvent>,
}

impl Device {
    /// Creates a device that waits for the accessory.
    pub fn new(config: DeviceConfig) -> Self {
        let link = Link::new(LinkConfig::device(
            config.link_params.clone(),
            config.initial_seq,
        ));
        Self {
            config,
            link,
            control_session: CONTROL_SESSION_ID,
            file_transfer_session: None,
            artwork_pending: None,
            reassembler: Reassembler::new(),
            accessory_key: None,
            rejected_once: false,
            wifi_requested: false,
            notified: false,
            wifi_information_due: None,
            now: None,
            summary: DeviceSummary::default(),
            events: VecDeque::new(),
        }
    }

    /// Feeds bytes received from the accessory.
    pub fn handle_input(&mut self, data: &[u8], now: Instant) {
        self.now = Some(now);
        self.link.handle_input(data, now);
        self.drain_link();
    }

    /// Next chunk of bytes for the accessory.
    pub fn poll_transmit(&mut self, now: Instant) -> Option<Bytes> {
        self.link.poll_transmit(now)
    }

    /// When [`Device::handle_timeout`] should next be called.
    pub fn poll_timeout(&self) -> Option<Instant> {
        [self.link.poll_timeout(), self.wifi_information_due]
            .into_iter()
            .flatten()
            .min()
    }

    /// Runs link timers, and sends a delayed answer to 0x5700 when it is due.
    pub fn handle_timeout(&mut self, now: Instant) {
        self.now = Some(now);
        self.link.handle_timeout(now);
        self.drain_link();
        if self.wifi_information_due.is_some_and(|due| now >= due) {
            self.wifi_information_due = None;
            self.send_wifi_information();
        }
    }

    /// Next observation.
    pub fn poll_event(&mut self) -> Option<DeviceEvent> {
        self.events.pop_front()
    }

    /// What the accessory delivered so far.
    pub fn summary(&self) -> &DeviceSummary {
        &self.summary
    }

    /// The underlying link's state.
    pub fn link_state(&self) -> LinkState {
        self.link.state()
    }

    /// The underlying link.
    pub fn link(&self) -> &Link {
        &self.link
    }

    fn drain_link(&mut self) {
        while let Some(event) = self.link.poll_event() {
            match event {
                LinkEvent::Connected(_) => {
                    self.control_session = self
                        .link
                        .peer_params()
                        .and_then(SyncParams::control_session)
                        .map_or(CONTROL_SESSION_ID, |s| s.id);
                    self.file_transfer_session = self
                        .link
                        .peer_params()
                        .and_then(SyncParams::file_transfer_session)
                        .copied();
                    self.summary.link_connected = true;
                    self.summary.accessory_link_params = self.link.peer_params().cloned();
                    self.events.push_back(DeviceEvent::LinkConnected);
                    if self.config.authenticate_first {
                        self.send(&Message::new(
                            msg::REQUEST_AUTHENTICATION_CERTIFICATE,
                            vec![],
                        ));
                    } else {
                        self.send(&Message::new(msg::START_IDENTIFICATION, vec![]));
                    }
                }
                LinkEvent::Data {
                    session_id,
                    payload,
                } => {
                    if self
                        .file_transfer_session
                        .as_ref()
                        .is_some_and(|session| session.id == session_id)
                    {
                        self.on_file_transfer(&payload);
                        continue;
                    }
                    if session_id != self.control_session {
                        self.problem(format!("data on undeclared session {session_id}"));
                        continue;
                    }
                    self.reassembler.push(&payload);
                    while let Some(result) = self.reassembler.next_message() {
                        match result {
                            Ok(message) => self.on_message(&message),
                            Err(err) => self.problem(format!("unparsable message: {err}")),
                        }
                    }
                }
                LinkEvent::PeerReset => {
                    self.reassembler.clear();
                    self.artwork_pending = None;
                }
                LinkEvent::Failed(reason) => {
                    self.events.push_back(DeviceEvent::LinkFailed(reason));
                }
            }
        }
    }

    fn on_message(&mut self, message: &Message) {
        debug!(id = format_args!("{:#06x}", message.id), "device rx");
        self.summary.received.push(message.id);
        match message.id {
            msg::IDENTIFICATION_INFORMATION => self.on_identification(message),
            msg::AUTHENTICATION_CERTIFICATE => self.on_certificate(message),
            msg::AUTHENTICATION_RESPONSE => self.on_response(message),
            msg::ACCESSORY_WIFI_CONFIGURATION_INFORMATION => self.on_wifi(message),
            msg::REQUEST_WIFI_INFORMATION => self.on_wifi_information_request(),
            msg::CARPLAY_START_SESSION => match CarPlayStartSession::from_message(message) {
                Ok(start) => {
                    if !self.declared_sent(msg::CARPLAY_START_SESSION) {
                        self.problem("0x4301 sent but not declared".into());
                    }
                    self.summary.start_session = Some(start.clone());
                    self.events.push_back(DeviceEvent::StartSession(start));
                }
                Err(err) => self.problem(format!("bad 0x4301: {err}")),
            },
            msg::START_NOW_PLAYING_UPDATES => self.on_start_now_playing(message),
            msg::START_ROUTE_GUIDANCE_UPDATES => self.on_start_route_guidance(message),
            msg::START_CALL_STATE_UPDATES
            | msg::START_COMMUNICATIONS_UPDATES
            | msg::START_POWER_UPDATES => self.on_attribute_subscription(message),
            msg::STOP_NOW_PLAYING_UPDATES
            | msg::STOP_ROUTE_GUIDANCE_UPDATES
            | msg::STOP_CALL_STATE_UPDATES
            | msg::STOP_COMMUNICATIONS_UPDATES
            | msg::STOP_POWER_UPDATES => {
                if !self.declared_sent(message.id) {
                    self.problem(format!("{:#06x} sent but not declared", message.id));
                }
                self.summary.stopped.push(message.id);
            }
            other => self.problem(format!("unexpected message {other:#06x}")),
        }
    }

    /// Records a Start message; the accessory must have declared it.
    fn subscribed(&mut self, id: u16) {
        if !self.declared_sent(id) {
            self.problem(format!("{id:#06x} sent but not declared"));
        }
        self.events.push_back(DeviceEvent::Subscribed(id));
    }

    fn on_start_now_playing(&mut self, message: &Message) {
        let request = match StartNowPlayingUpdates::from_message(message) {
            Ok(request) => request,
            Err(err) => {
                self.problem(format!("bad 0x5000: {err}"));
                return;
            }
        };
        self.subscribed(message.id);
        self.summary.now_playing_request = Some(request.clone());
        let artwork = match (&self.config.artwork, &self.file_transfer_session) {
            (Some(data), Some(session)) if request.requests_artwork() => {
                Some((*session, data.clone()))
            }
            _ => None,
        };
        let updates = self.config.now_playing.clone();
        for (index, mut update) in updates.into_iter().enumerate() {
            if index == 0 && artwork.is_some() {
                update
                    .media_item
                    .get_or_insert_with(MediaItemAttributes::default)
                    .artwork_file_transfer_identifier = Some(self.config.artwork_transfer_id);
            }
            match filter_now_playing(&update, &request).and_then(|update| update.to_message()) {
                Ok(message) => self.send_update(&message),
                Err(err) => self.problem(format!("cannot build 0x5001: {err}")),
            }
        }
        if let Some((session, data)) = artwork {
            self.offer_artwork(session, data);
        }
    }

    fn on_start_route_guidance(&mut self, message: &Message) {
        let request = match StartRouteGuidanceUpdates::from_message(message) {
            Ok(request) => request,
            Err(err) => {
                self.problem(format!("bad 0x5200: {err}"));
                return;
            }
        };
        self.subscribed(message.id);
        self.summary.route_guidance_request = Some(request.clone());
        let declared: Vec<u16> = self
            .summary
            .identification
            .as_ref()
            .map(|info| {
                info.route_guidance_displays
                    .iter()
                    .map(|component| component.identifier)
                    .collect()
            })
            .unwrap_or_default();
        if request.component_identifiers.is_empty()
            || !request
                .component_identifiers
                .iter()
                .all(|id| declared.contains(id))
        {
            self.problem(format!(
                "0x5200 names components {:?}, declared {declared:?}",
                request.component_identifiers
            ));
            return;
        }
        let components = Some(request.component_identifiers.clone());
        let mut messages = Vec::new();
        for mut update in self.config.route_guidance.clone() {
            update.component_identifiers.clone_from(&components);
            if !request.source_name {
                update.source_name = None;
            }
            if !request.source_supports_route_guidance {
                update.source_supports_route_guidance = None;
            }
            if !request.destination_time_zone_offset {
                update.destination_time_zone_offset_minutes = None;
            }
            messages.push(update.to_message());
        }
        for mut maneuver in self.config.maneuvers.clone() {
            maneuver.component_identifiers.clone_from(&components);
            if !request.supports_exit_info {
                maneuver.exit_info = None;
            }
            messages.push(maneuver.to_message());
        }
        for mut lanes in self.config.lane_guidance.clone() {
            lanes.component_identifiers.clone_from(&components);
            messages.push(lanes.to_message());
        }
        for message in messages {
            match message {
                Ok(message) => self.send_update(&message),
                Err(err) => self.problem(format!("cannot build a route guidance update: {err}")),
            }
        }
    }

    fn on_attribute_subscription(&mut self, message: &Message) {
        let subscription = AttributeSubscription::from_message(message);
        self.subscribed(message.id);
        self.summary
            .attribute_subscriptions
            .push(subscription.clone());
        let messages: Vec<Result<Message, MessageError>> = match message.id {
            msg::START_CALL_STATE_UPDATES => self
                .config
                .call_states
                .iter()
                .map(CallStateUpdate::to_message)
                .collect(),
            msg::START_COMMUNICATIONS_UPDATES => self
                .config
                .communications
                .iter()
                .map(CommunicationsUpdate::to_message)
                .collect(),
            _ => self
                .config
                .power
                .iter()
                .map(PowerUpdate::to_message)
                .collect(),
        };
        for message in messages {
            match message {
                Ok(mut message) => {
                    message
                        .params
                        .retain(|param| subscription.attributes.contains(&param.id));
                    self.send_update(&message);
                }
                Err(err) => self.problem(format!("cannot build an update: {err}")),
            }
        }
    }

    /// Sends an update the accessory subscribed to; it must have declared receiving it.
    fn send_update(&mut self, message: &Message) {
        if !self.declared_received(message.id) {
            self.problem(format!(
                "subscribed to {:#06x} without declaring it received",
                message.id
            ));
            return;
        }
        self.summary.updates_sent.push(message.id);
        self.send(message);
    }

    /// Sends the artwork's Setup datagram; the data follows the accessory's Start.
    fn offer_artwork(&mut self, session: SessionDescriptor, data: Bytes) {
        let transfer_id = self.config.artwork_transfer_id;
        let setup = Setup {
            file_size: u64::try_from(data.len()).unwrap_or(u64::MAX),
            // Session version 1 has no file type in Setup.
            file_type: (session.version >= 2).then_some(FileType::NowPlayingArtwork),
            setup_data: Bytes::new(),
        };
        self.artwork_pending = Some((transfer_id, data));
        self.send_datagram(session.id, &setup.to_datagram(transfer_id));
    }

    fn on_file_transfer(&mut self, payload: &[u8]) {
        let datagram = match Datagram::decode(payload) {
            Ok(datagram) => datagram,
            Err(err) => {
                self.problem(format!("bad file transfer datagram: {err}"));
                return;
            }
        };
        let Some(session) = self.file_transfer_session.as_ref().map(|s| s.id) else {
            return;
        };
        let pending = self
            .artwork_pending
            .as_ref()
            .filter(|(id, _)| *id == datagram.transfer_id)
            .map(|(_, data)| data.clone());
        let Some(data) = pending else {
            self.problem(format!(
                "{:?} for unknown transfer {}",
                datagram.kind, datagram.transfer_id
            ));
            return;
        };
        let result = match datagram.kind {
            DatagramKind::Start => {
                let chunk = self
                    .config
                    .artwork_chunk_len
                    .min(
                        self.link
                            .max_payload_len()
                            .saturating_sub(DATAGRAM_HEADER_LEN),
                    )
                    .max(1);
                for piece in data_datagrams(datagram.transfer_id, &data, chunk) {
                    self.send_datagram(session, &piece);
                }
                return;
            }
            DatagramKind::Pause => return,
            DatagramKind::Success => FileTransferResult::Success,
            DatagramKind::Failure => FileTransferResult::Failure,
            DatagramKind::Cancel => FileTransferResult::Cancelled,
            other => {
                self.problem(format!("unexpected file transfer datagram {other:?}"));
                return;
            }
        };
        self.artwork_pending = None;
        self.summary.artwork_result = Some(result);
        self.events.push_back(DeviceEvent::FileTransferFinished {
            transfer_id: datagram.transfer_id,
            result,
        });
    }

    fn send_datagram(&mut self, session: u8, datagram: &Datagram) {
        if let Err(err) = self.link.send(session, datagram.encode()) {
            self.problem(format!("link refused a file transfer datagram: {err}"));
        }
    }

    fn on_identification(&mut self, message: &Message) {
        self.summary.identification_attempts += 1;
        let (parsed, mut rejected) = match IdentificationInformation::from_message(message) {
            Ok(info) => {
                let problems = validate_identification(message, &info);
                self.summary.identification = Some(info);
                (true, problems)
            }
            Err(err) => {
                self.problem(format!("bad 0x1D01: {err}"));
                (false, Vec::new())
            }
        };
        if rejected.is_empty() && parsed && !self.rejected_once {
            rejected = message
                .params
                .iter()
                .map(|param| param.id)
                .filter(|id| self.config.reject_params_once.contains(id))
                .collect();
            rejected.dedup();
            self.rejected_once = !rejected.is_empty();
        }
        if rejected.is_empty() && parsed {
            self.summary.identification_accepted = true;
            self.send(&Message::new(msg::IDENTIFICATION_ACCEPTED, vec![]));
            self.events.push_back(DeviceEvent::IdentificationAccepted);
            if self.config.authenticate_first {
                self.after_authentication_and_identification();
            } else {
                self.send(&Message::new(
                    msg::REQUEST_AUTHENTICATION_CERTIFICATE,
                    vec![],
                ));
            }
        } else {
            self.summary
                .identification_rejections
                .push(rejected.clone());
            self.send(
                &IdentificationRejected {
                    rejected: rejected.clone(),
                }
                .to_message(),
            );
            self.events
                .push_back(DeviceEvent::IdentificationRejected(rejected));
        }
    }

    fn on_certificate(&mut self, message: &Message) {
        let certificate = match AuthenticationCertificate::from_message(message) {
            Ok(parsed) => parsed.certificate,
            Err(err) => {
                self.problem(format!("bad 0xAA01: {err}"));
                self.fail_authentication();
                return;
            }
        };
        self.summary.certificate = Some(certificate.clone());
        if self.config.stall_after_certificate {
            debug!("device going quiet after the certificate");
            return;
        }
        match carplay_mfi::certificate_public_key(&certificate) {
            Ok(key) => {
                self.accessory_key = Some(key);
                self.summary.challenge = Some(self.config.challenge);
                self.send(
                    &AuthenticationChallenge {
                        challenge: Bytes::copy_from_slice(&self.config.challenge),
                    }
                    .to_message(),
                );
            }
            Err(err) => {
                self.problem(format!("certificate has no usable public key: {err}"));
                self.fail_authentication();
            }
        }
    }

    fn on_response(&mut self, message: &Message) {
        let verified = match (
            AuthenticationResponse::from_message(message),
            &self.accessory_key,
        ) {
            (Ok(response), Some(key)) => {
                Signature::from_slice(&response.response).is_ok_and(|signature| {
                    key.verify_prehash(&self.config.challenge, &signature)
                        .is_ok()
                })
            }
            (Err(err), _) => {
                self.problem(format!("bad 0xAA03: {err}"));
                false
            }
            (Ok(_), None) => {
                self.problem("0xAA03 before a certificate".into());
                false
            }
        };
        self.summary.authenticated = Some(verified);
        self.events
            .push_back(DeviceEvent::AuthenticationVerified(verified));
        if !verified {
            self.fail_authentication();
            return;
        }
        self.send(&Message::new(msg::AUTHENTICATION_SUCCEEDED, vec![]));
        if self.config.authenticate_first {
            self.send(&Message::new(msg::START_IDENTIFICATION, vec![]));
        } else {
            self.after_authentication_and_identification();
        }
    }

    fn fail_authentication(&mut self) {
        self.summary.authenticated = Some(false);
        self.send(&Message::new(msg::AUTHENTICATION_FAILED, vec![]));
    }

    /// Both identification and authentication are done: ask for the access point.
    fn after_authentication_and_identification(&mut self) {
        if self.wifi_requested {
            return;
        }
        self.wifi_requested = true;
        if self.declared_received(msg::REQUEST_ACCESSORY_WIFI_CONFIGURATION_INFORMATION) {
            self.send(&Message::new(
                msg::REQUEST_ACCESSORY_WIFI_CONFIGURATION_INFORMATION,
                vec![],
            ));
        } else {
            self.problem("accessory does not accept 0x5702".into());
        }
    }

    fn on_wifi(&mut self, message: &Message) {
        let wifi = match AccessoryWifiConfiguration::from_message(message) {
            Ok(wifi) => wifi,
            Err(err) => {
                self.problem(format!("bad 0x5703: {err}"));
                return;
            }
        };
        if !self.declared_sent(msg::ACCESSORY_WIFI_CONFIGURATION_INFORMATION) {
            self.problem("0x5703 sent but not declared".into());
        }
        self.summary.wifi_messages += 1;
        self.summary.wifi = Some(wifi.clone());
        self.events.push_back(DeviceEvent::WifiCredentials(wifi));
        if !self.notified {
            self.notified = true;
            self.send_notifications();
        }
    }

    /// RequestWiFiInformation (0x5700): answers with the configured network, if any, at
    /// once or after the configured delay.
    fn on_wifi_information_request(&mut self) {
        self.summary.wifi_information_requests += 1;
        if !self.declared_sent(msg::REQUEST_WIFI_INFORMATION) {
            self.problem("0x5700 sent but not declared".into());
        }
        let delay = self.config.wifi_information_delay;
        match self.now {
            Some(now) if !delay.is_zero() => self.wifi_information_due = Some(now + delay),
            _ => self.send_wifi_information(),
        }
    }

    /// WiFiInformation (0x5701) with the configured network, if any.
    fn send_wifi_information(&mut self) {
        let Some(answer) = self.config.wifi_information.clone() else {
            return;
        };
        if self.declared_received(msg::WIFI_INFORMATION) {
            self.send(&answer.to_message());
        } else {
            self.problem("accessory does not accept 0x5701".into());
        }
    }

    /// The notifications iOS sends after the access point, each only if declared.
    fn send_notifications(&mut self) {
        let config = self.config.clone();
        let candidates = [
            DeviceInformationUpdate { name: config.name }.to_message(),
            DeviceLanguageUpdate {
                language: config.language,
            }
            .to_message(),
            config.time.to_message(),
            DeviceUuidUpdate { uuid: config.uuid }.to_message(),
            WirelessCarPlayUpdate { available: true }.to_message(),
            DeviceTransportIdentifiers {
                bluetooth: Some(config.bluetooth_identifier.clone()),
                usb: Some(config.usb_identifier),
            }
            .to_message(),
        ];
        for message in candidates {
            if self.declared_received(message.id) {
                self.send(&message);
            }
        }
        if self.declared_received(msg::CARPLAY_AVAILABILITY) {
            let availability = CarPlayAvailability {
                wired: Some(TransportAvailability {
                    available: false,
                    transport_identifier: None,
                }),
                wireless: Some(TransportAvailability {
                    available: true,
                    transport_identifier: Some(config.bluetooth_identifier),
                }),
                theme_assets_available: None,
            };
            match availability.to_message() {
                Ok(message) => self.send(&message),
                Err(err) => self.problem(format!("cannot build 0x4300: {err}")),
            }
        }
    }

    fn declared_received(&self, id: u16) -> bool {
        self.summary
            .identification
            .as_ref()
            .is_some_and(|info| info.messages_received.contains(&id))
    }

    fn declared_sent(&self, id: u16) -> bool {
        self.summary
            .identification
            .as_ref()
            .is_some_and(|info| info.messages_sent.contains(&id))
    }

    fn send(&mut self, message: &Message) {
        let bytes = match message.encode() {
            Ok(bytes) => bytes,
            Err(err) => {
                self.problem(format!("cannot encode {:#06x}: {err}", message.id));
                return;
            }
        };
        for piece in split_for_link(bytes, self.link.max_payload_len()) {
            if let Err(err) = self.link.send(self.control_session, piece) {
                self.problem(format!("link refused {:#06x}: {err}", message.id));
                return;
            }
        }
    }

    fn problem(&mut self, problem: String) {
        warn!(%problem, "simulated device");
        self.summary.problems.push(problem.clone());
        self.events.push_back(DeviceEvent::Problem(problem));
    }
}

/// Cuts a Now Playing update down to the attributes `request` asked for.
fn filter_now_playing(
    update: &NowPlayingUpdate,
    request: &StartNowPlayingUpdates,
) -> Result<NowPlayingUpdate, MessageError> {
    fn keep(params: Vec<Param>, wanted: &[u16]) -> Option<Vec<Param>> {
        let kept: Vec<Param> = params
            .into_iter()
            .filter(|param| wanted.contains(&param.id))
            .collect();
        (!kept.is_empty()).then_some(kept)
    }
    let media_item = match &update.media_item {
        Some(item) => keep(item.to_params()?, &request.media_item_attributes)
            .map(|params| MediaItemAttributes::from_params(&params)),
        None => None,
    };
    let playback = match &update.playback {
        Some(playback) => keep(playback.to_params()?, &request.playback_attributes)
            .map(|params| PlaybackAttributes::from_params(&params)),
        None => None,
    };
    Ok(NowPlayingUpdate {
        media_item,
        playback,
        other: Vec::new(),
    })
}

/// Checks a parsed 0x1D01 and returns the parameter IDs to reject.
///
/// Rules: parameters in ascending order; at least one supported language; message lists
/// without duplicates, with 0x5702 received and 0x5703 sent, 0x4300/0x4301 and
/// 0x5700/0x5701 each declared together or not at all; each metadata subscription's Start
/// and Stop sent together or not at all, and its Start with
/// its update received (0x5000/0x5002 with 0x5001, 0x5200/0x5203 with 0x5201,
/// 0x4154/0x4156 with 0x4155, 0x4157/0x4159 with 0x4158, 0xAE00/0xAE02 with 0xAE01); 0x5200
/// only with a route guidance display component; a Bluetooth component
/// carrying iAP2 and a wireless CarPlay component supporting CarPlay; distinct component
/// identifiers.
pub fn validate_identification(message: &Message, info: &IdentificationInformation) -> Vec<u16> {
    let mut rejected = Vec::new();
    let mut reject = |id: u16| {
        if !rejected.contains(&id) {
            rejected.push(id);
        }
    };
    if let Some(pair) = message
        .params
        .windows(2)
        .find(|pair| pair[0].id > pair[1].id)
    {
        reject(pair[1].id);
    }
    if info.supported_languages.is_empty() {
        reject(ident_param::SUPPORTED_LANGUAGE);
    }
    let has_duplicates = |list: &[u16]| {
        let mut sorted = list.to_vec();
        sorted.sort_unstable();
        sorted.windows(2).any(|pair| pair[0] == pair[1])
    };
    if has_duplicates(&info.messages_sent)
        || !info
            .messages_sent
            .contains(&msg::ACCESSORY_WIFI_CONFIGURATION_INFORMATION)
    {
        reject(ident_param::MESSAGES_SENT_BY_ACCESSORY);
    }
    if has_duplicates(&info.messages_received)
        || !info
            .messages_received
            .contains(&msg::REQUEST_ACCESSORY_WIFI_CONFIGURATION_INFORMATION)
    {
        reject(ident_param::MESSAGES_RECEIVED_FROM_DEVICE);
    }
    let start_sent = info.messages_sent.contains(&msg::CARPLAY_START_SESSION);
    let availability_received = info.messages_received.contains(&msg::CARPLAY_AVAILABILITY);
    if start_sent != availability_received {
        reject(ident_param::MESSAGES_SENT_BY_ACCESSORY);
        reject(ident_param::MESSAGES_RECEIVED_FROM_DEVICE);
    }
    if info.messages_sent.contains(&msg::REQUEST_WIFI_INFORMATION)
        != info.messages_received.contains(&msg::WIFI_INFORMATION)
    {
        reject(ident_param::MESSAGES_SENT_BY_ACCESSORY);
        reject(ident_param::MESSAGES_RECEIVED_FROM_DEVICE);
    }
    for (start, stop, update) in [
        (
            msg::START_NOW_PLAYING_UPDATES,
            msg::STOP_NOW_PLAYING_UPDATES,
            msg::NOW_PLAYING_UPDATE,
        ),
        (
            msg::START_ROUTE_GUIDANCE_UPDATES,
            msg::STOP_ROUTE_GUIDANCE_UPDATES,
            msg::ROUTE_GUIDANCE_UPDATE,
        ),
        (
            msg::START_CALL_STATE_UPDATES,
            msg::STOP_CALL_STATE_UPDATES,
            msg::CALL_STATE_UPDATE,
        ),
        (
            msg::START_COMMUNICATIONS_UPDATES,
            msg::STOP_COMMUNICATIONS_UPDATES,
            msg::COMMUNICATIONS_UPDATE,
        ),
        (
            msg::START_POWER_UPDATES,
            msg::STOP_POWER_UPDATES,
            msg::POWER_UPDATE,
        ),
    ] {
        if info.messages_sent.contains(&start) != info.messages_sent.contains(&stop) {
            reject(ident_param::MESSAGES_SENT_BY_ACCESSORY);
        }
        if info.messages_sent.contains(&start) && !info.messages_received.contains(&update) {
            reject(ident_param::MESSAGES_RECEIVED_FROM_DEVICE);
        }
    }
    if info
        .messages_sent
        .contains(&msg::START_ROUTE_GUIDANCE_UPDATES)
        && info.route_guidance_displays.is_empty()
    {
        reject(ident_param::MESSAGES_SENT_BY_ACCESSORY);
    }
    if !info
        .bluetooth_transport
        .as_ref()
        .is_some_and(|bt| bt.supports_iap2)
    {
        reject(ident_param::BLUETOOTH_TRANSPORT_COMPONENT);
    }
    if !info
        .wireless_carplay_transport
        .as_ref()
        .is_some_and(|w| w.supports_carplay)
    {
        reject(ident_param::WIRELESS_CARPLAY_TRANSPORT_COMPONENT);
    }
    let mut component_ids = Vec::new();
    for (param, id) in [
        (
            ident_param::BLUETOOTH_TRANSPORT_COMPONENT,
            info.bluetooth_transport.as_ref().map(|c| c.identifier),
        ),
        (
            ident_param::VEHICLE_INFORMATION_COMPONENT,
            info.vehicle_information.as_ref().map(|c| c.identifier),
        ),
        (
            ident_param::WIRELESS_CARPLAY_TRANSPORT_COMPONENT,
            info.wireless_carplay_transport
                .as_ref()
                .map(|c| c.identifier),
        ),
    ]
    .into_iter()
    .chain(info.route_guidance_displays.iter().map(|c| {
        (
            ident_param::ROUTE_GUIDANCE_DISPLAY_COMPONENT,
            Some(c.identifier),
        )
    })) {
        if let Some(id) = id {
            if component_ids.contains(&id) {
                reject(param);
            }
            component_ids.push(id);
        }
    }
    rejected
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::control::Param;
    use crate::control::identification::{
        BluetoothTransportComponent, PowerProvidingCapability, RouteGuidanceDisplayComponent,
        WirelessCarPlayTransportComponent,
    };

    fn good() -> IdentificationInformation {
        IdentificationInformation {
            name: "N".into(),
            model_identifier: "M".into(),
            manufacturer: "F".into(),
            serial_number: "S".into(),
            firmware_version: "1".into(),
            hardware_version: "1".into(),
            messages_sent: vec![0x5703, 0x4301],
            messages_received: vec![0x5702, 0x4E0D, 0x4E0E, 0x4300],
            power_providing_capability: PowerProvidingCapability::None,
            maximum_current_drawn_ma: 0,
            current_language: "en".into(),
            supported_languages: vec!["en".into()],
            bluetooth_transport: Some(BluetoothTransportComponent {
                identifier: 0,
                name: "Bluetooth".into(),
                supports_iap2: true,
                mac_address: [1, 2, 3, 4, 5, 6],
            }),
            vehicle_information: None,
            wireless_carplay_transport: Some(WirelessCarPlayTransportComponent {
                identifier: 1,
                name: "W".into(),
                supports_iap2: true,
                supports_carplay: true,
            }),
            route_guidance_displays: vec![],
            product_plan_uid: None,
            other_params: vec![],
        }
    }

    fn route_guidance_display(identifier: u16) -> RouteGuidanceDisplayComponent {
        RouteGuidanceDisplayComponent {
            identifier,
            name: "RouteGuidance".into(),
            max_current_road_name_length: None,
            max_destination_name_length: None,
            max_after_maneuver_road_name_length: None,
            max_maneuver_description_length: None,
            max_guidance_maneuver_storage_capacity: None,
            max_lane_guidance_description_length: None,
            max_lane_guidance_storage_capacity: None,
        }
    }

    fn check(info: &IdentificationInformation) -> Vec<u16> {
        validate_identification(&info.to_message().unwrap(), info)
    }

    #[test]
    fn accepts_a_consistent_identification() {
        assert_eq!(check(&good()), Vec::<u16>::new());
    }

    #[test]
    fn wifi_information_messages_must_come_as_a_pair() {
        let mut info = good();
        info.messages_sent.push(msg::REQUEST_WIFI_INFORMATION);
        assert_eq!(
            check(&info),
            [
                ident_param::MESSAGES_SENT_BY_ACCESSORY,
                ident_param::MESSAGES_RECEIVED_FROM_DEVICE
            ]
        );
        info.messages_received.push(msg::WIFI_INFORMATION);
        assert_eq!(check(&info), Vec::<u16>::new());
    }

    #[test]
    fn start_session_messages_must_come_as_a_pair() {
        let mut info = good();
        info.messages_received.retain(|&id| id != 0x4300);
        assert_eq!(check(&info), [6, 7]);
    }

    #[test]
    fn wifi_messages_and_components_are_required() {
        let mut info = good();
        info.messages_sent = vec![0x4301];
        info.wireless_carplay_transport = None;
        assert_eq!(check(&info), [6, 24]);
        let mut info = good();
        if let Some(bt) = info.bluetooth_transport.as_mut() {
            bt.identifier = 1;
        }
        assert_eq!(check(&info), [24], "duplicate component identifier");
    }

    #[test]
    fn subscriptions_need_their_updates_and_components() {
        let mut info = good();
        info.messages_sent.extend([0x5000, 0x5002, 0x5200, 0x5203]);
        info.messages_received.extend([0x5001, 0x5201]);
        info.route_guidance_displays = vec![route_guidance_display(3)];
        assert_eq!(check(&info), Vec::<u16>::new());

        let mut missing_stop = info.clone();
        missing_stop.messages_sent.retain(|&id| id != 0x5203);
        assert_eq!(check(&missing_stop), [6], "Start without its Stop");
        let mut missing_start = good();
        missing_start.messages_sent.push(0xAE02);
        assert_eq!(check(&missing_start), [6], "Stop without its Start");

        let mut missing_update = info.clone();
        missing_update.messages_received.retain(|&id| id != 0x5001);
        assert_eq!(check(&missing_update), [7]);

        let mut missing_component = info.clone();
        missing_component.route_guidance_displays.clear();
        assert_eq!(check(&missing_component), [6]);

        let mut clashing = info;
        clashing.route_guidance_displays = vec![route_guidance_display(1)];
        assert_eq!(
            check(&clashing),
            [30],
            "same identifier as the wireless component"
        );
    }

    #[test]
    fn now_playing_is_cut_to_the_requested_attributes() {
        let request = StartNowPlayingUpdates {
            media_item_attributes: vec![1],
            playback_attributes: vec![],
        };
        let filtered = filter_now_playing(&sample_now_playing(), &request).unwrap();
        assert_eq!(
            filtered,
            NowPlayingUpdate {
                media_item: Some(MediaItemAttributes {
                    title: Some("Simulated Song".into()),
                    ..MediaItemAttributes::default()
                }),
                playback: None,
                other: Vec::new(),
            }
        );
    }

    #[test]
    fn parameters_must_ascend() {
        let info = good();
        let mut message = info.to_message().unwrap();
        message.params.push(Param::utf8(ident_param::NAME, "again"));
        assert_eq!(validate_identification(&message, &info), [0]);
    }
}
