//! The accessory (head unit) side of the wireless CarPlay bootstrap over iAP2.
//!
//! [`Accessory`] is a sans-IO state machine on top of [`Link`], with the same shape: feed it
//! received bytes with [`Accessory::handle_input`], write out what
//! [`Accessory::poll_transmit`] returns, call [`Accessory::handle_timeout`] at
//! [`Accessory::poll_timeout`], and act on [`Accessory::poll_event`].
//!
//! On the control session it answers, in whatever order the device asks:
//!
//! - StartIdentification (0x1D00) with IdentificationInformation (0x1D01);
//! - RequestAuthenticationCertificate (0xAA00) with the coprocessor's certificate, verbatim
//!   (0xAA01), and RequestAuthenticationChallengeResponse (0xAA02) with the coprocessor's
//!   signature over the challenge, signed as-is (0xAA03);
//! - RequestAccessoryWiFiConfigurationInformation (0x5702) with the access point (0x5703),
//!   sent once more after DeviceTransportIdentifierNotification (0x4E0E); in shared-network
//!   mode it can first ask the device for its own network (RequestWiFiInformation, 0x5700;
//!   see [`DeviceWifiRequest`]);
//! - CarPlayAvailability (0x4300) with CarPlayStartSession (0x4301), when declared.
//!
//! Once identification is accepted and authentication has succeeded (in either order), it
//! subscribes to the metadata chosen in [`AccessoryConfig::subscriptions`]: Now Playing
//! (0x5000), route guidance (0x5200, for the display component declared in identification),
//! call state (0x4154), communications (0x4157) and power (0xAE00). What the device sends
//! back comes out as [`AccessoryEvent::NowPlaying`], [`AccessoryEvent::RouteGuidance`] and
//! the like, one event per message, each carrying only the attributes that changed (merge
//! them, e.g. with [`NowPlayingUpdate::merge`]). Now Playing artwork arrives on a file
//! transfer session the accessory declares in its link parameters and comes out as
//! [`AccessoryEvent::NowPlayingArtwork`]; match its transfer identifier against
//! [`MediaItemAttributes::artwork_file_transfer_identifier`].
//!
//! When the device asks for Wi-Fi credentials or the start-session endpoint before they are
//! configured, the answer goes out as soon as [`Accessory::set_wifi_credentials`] or
//! [`Accessory::set_start_session`] provides them (which also lets the application wait
//! for user confirmation first).
//!
//! Driving it over a transport (RFCOMM socket, or the AirPlay iAP2 tunnel with
//! [`LinkProfile::ZeroAck`]); input may arrive in chunks of any size:
//!
//! ```no_run
//! use std::sync::Arc;
//! use std::time::{Duration, Instant};
//!
//! use carplay_iap2::accessory::{Accessory, AccessoryConfig, AccessoryEvent, LinkProfile};
//!
//! /// Your transport: write bytes; read with a deadline (`None` on timeout).
//! trait Transport {
//!     fn write(&mut self, bytes: &[u8]);
//!     fn read(&mut self, deadline: Option<Instant>) -> Option<Vec<u8>>;
//! }
//!
//! fn run(
//!     transport: &mut impl Transport,
//!     coprocessor: Arc<dyn carplay_mfi::Coprocessor>,
//! ) -> Result<(), carplay_iap2::accessory::ConfigError> {
//!     let config = AccessoryConfig::new("Car", "HU-1", "Example", "SN-1", [2, 0, 0, 1, 2, 3]);
//!     let mut accessory = Accessory::new(config, coprocessor, LinkProfile::Bluetooth)?;
//!     accessory.start(Instant::now());
//!     loop {
//!         let now = Instant::now();
//!         while let Some(bytes) = accessory.poll_transmit(now) {
//!             transport.write(&bytes);
//!         }
//!         while let Some(event) = accessory.poll_event() {
//!             match event {
//!                 // Call set_wifi_credentials here if none are configured yet.
//!                 AccessoryEvent::WifiCredentialsRequested => {}
//!                 AccessoryEvent::LinkFailed(_) => return Ok(()),
//!                 _ => {}
//!             }
//!         }
//!         match transport.read(accessory.poll_timeout()) {
//!             Some(bytes) => accessory.handle_input(&bytes, Instant::now()),
//!             None => accessory.handle_timeout(Instant::now()),
//!         }
//!     }
//! }
//! ```

mod config;
#[cfg(test)]
mod tests;

use std::collections::VecDeque;
use std::fmt;
use std::sync::Arc;
use std::time::{Duration, Instant};

use bytes::Bytes;
use carplay_mfi::Coprocessor;
use rand_core::{OsRng, RngCore};
use tracing::{debug, trace, warn};

pub use self::config::{
    AccessoryConfig, ConfigError, DEVICE_WIFI_WAIT, DeviceWifiRequest, LinkProfile,
    StartSessionInfo, Subscriptions, VehicleInfo, WifiCredentials, WifiSecurity,
};
use crate::control::authentication::{
    AuthenticationCertificate, AuthenticationChallenge, AuthenticationResponse,
};
use crate::control::calls::{CallStateUpdate, CommunicationsUpdate};
use crate::control::carplay::{CarPlayAvailability, CarPlayStartSession, WirelessSessionEndpoint};
use crate::control::identification::{
    BluetoothTransportComponent, IdentificationInformation, IdentificationRejected,
    PowerProvidingCapability, RouteGuidanceDisplayComponent, VehicleInformationComponent,
    WirelessCarPlayTransportComponent,
};
use crate::control::ids::{identification as ident_param, msg};
use crate::control::notifications::{
    DeviceInformationUpdate, DeviceLanguageUpdate, DeviceTimeUpdate, DeviceTransportIdentifiers,
    DeviceUuidUpdate, WirelessCarPlayUpdate,
};
#[cfg(doc)]
use crate::control::now_playing::MediaItemAttributes;
use crate::control::now_playing::{NowPlayingUpdate, StartNowPlayingUpdates};
use crate::control::power::PowerUpdate;
use crate::control::route_guidance::{
    LaneGuidanceInformation, RouteGuidanceManeuverUpdate, RouteGuidanceUpdate,
    StartRouteGuidanceUpdates,
};
use crate::control::subscription::AttributeSubscription;
use crate::control::wifi::{
    AccessoryWifiConfiguration, RequestWifiInformation, WifiInformation, WifiInformationStatus,
    WifiSecurityType,
};
use crate::control::{Message, MessageError, Reassembler, split_for_link};
use crate::file_transfer::{self, FileType, TransferEvent, TransferFailure};
use crate::link::{
    CONTROL_SESSION_ID, Link, LinkEvent, LinkFailure, LinkState, SendError, SyncParams,
};
use crate::shared_network::{DeviceNetwork, SharedNetwork, SharedNetworkError, SharedSettings};

/// Transport component identifier of the Bluetooth component (17).
pub const BLUETOOTH_COMPONENT_ID: u16 = 0;
/// Transport component identifier of the wireless CarPlay component (24).
pub const WIRELESS_CARPLAY_COMPONENT_ID: u16 = 1;
/// Component identifier of the vehicle information component (20).
pub const VEHICLE_INFORMATION_COMPONENT_ID: u16 = 2;
/// Name of the Bluetooth transport component.
pub const BLUETOOTH_COMPONENT_NAME: &str = "Bluetooth";
/// Wireless CarPlay component name used when neither a name nor an SSID is configured.
pub const DEFAULT_WIRELESS_COMPONENT_NAME: &str = "WirelessCarPlayTransport";
/// Component identifier of the route guidance display component (0x1D01 parameter 30);
/// StartRouteGuidanceUpdates (0x5200) names it.
pub const ROUTE_GUIDANCE_COMPONENT_ID: u16 = 3;
/// Name of the route guidance display component.
pub const ROUTE_GUIDANCE_COMPONENT_NAME: &str = "RouteGuidance";
/// Longest road name, destination name, maneuver description and lane guidance
/// description the route guidance component accepts (sub-parameters 2-5 and 7).
pub const ROUTE_GUIDANCE_MAX_TEXT_LENGTH: u16 = 128;
/// Maneuvers and lane guidance entries the route guidance component keeps (sub-parameters 6
/// and 8).
pub const ROUTE_GUIDANCE_STORAGE_CAPACITY: u16 = 50;
/// Until the phone sends its first route guidance message on a link, StartRouteGuidanceUpdates
/// (0x5200) goes out again: [`ROUTE_GUIDANCE_FAST_RESENDS`] times this far apart, then every
/// [`ROUTE_GUIDANCE_RESEND_SLOW`]: a phone has been seen ignoring the first
/// request.
pub const ROUTE_GUIDANCE_RESEND_FAST: Duration = Duration::from_secs(2);
/// See [`ROUTE_GUIDANCE_RESEND_FAST`].
pub const ROUTE_GUIDANCE_FAST_RESENDS: u32 = 5;
/// See [`ROUTE_GUIDANCE_RESEND_FAST`].
pub const ROUTE_GUIDANCE_RESEND_SLOW: Duration = Duration::from_secs(30);

/// Something the application should know about or act on.
#[derive(Debug, Clone, PartialEq, Eq)]
#[allow(
    clippy::large_enum_variant,
    reason = "events are drained one at a time; boxing the metadata would only complicate \
              matching (allow, not expect: on 32-bit targets the variants stay under the limit)"
)]
pub enum AccessoryEvent {
    /// The iAP2 link is up with these (the device's) parameters.
    LinkConnected(SyncParams),
    /// The device reset the link; identification and authentication start over.
    LinkReset,
    /// The link failed; the transport should be closed.
    LinkFailed(LinkFailure),
    /// IdentificationInformation (0x1D01) was sent.
    IdentificationSent {
        /// True when it leaves out what a rejection named: the retry, and every
        /// identification after a link reset that follows it (the reduction is kept).
        reduced: bool,
    },
    /// The device accepted identification (0x1D02).
    IdentificationAccepted,
    /// The device rejected identification (0x1D03).
    IdentificationRejected {
        /// The rejected 0x1D01 parameter IDs.
        rejected: Vec<u16>,
        /// True if a reduced identification was sent in response.
        retrying: bool,
    },
    /// The device accepted the authentication response (0xAA05).
    AuthenticationSucceeded,
    /// The device rejected the authentication response (0xAA04).
    AuthenticationFailed,
    /// The device asked for the access point (0x5702). If no credentials are configured,
    /// provide them with [`Accessory::set_wifi_credentials`].
    WifiCredentialsRequested,
    /// The access point was sent (0x5703).
    WifiCredentialsSent,
    /// Shared-network mode: RequestWiFiInformation (0x5700) was sent. iOS asks the user
    /// whether to share its Wi-Fi network with the accessory.
    DeviceWifiRequested,
    /// Shared-network mode: what came of asking the device for its network.
    DeviceWifi(DeviceWifiOutcome),
    /// Shared-network mode: the network handed over in 0x5703 and 0x4301 (its origins say
    /// where the SSID and passphrase came from), or why no network qualifies.
    SharedNetwork(Result<SharedNetwork, SharedNetworkError>),
    /// WirelessCarPlayUpdate (0x4E0D).
    WirelessCarPlayAvailable(bool),
    /// DeviceTransportIdentifierNotification (0x4E0E). Store the Bluetooth identifier to
    /// recognise the device on reconnect.
    DeviceTransportIdentifiers {
        /// The device's Bluetooth identifier.
        bluetooth: Option<String>,
        /// The device's USB identifier.
        usb: Option<String>,
    },
    /// DeviceInformationUpdate (0x4E09): the device's name.
    DeviceName(String),
    /// DeviceLanguageUpdate (0x4E0A).
    DeviceLanguage(String),
    /// DeviceTimeUpdate (0x4E0B).
    DeviceTime(DeviceTimeUpdate),
    /// DeviceUUIDUpdate (0x4E0C).
    DeviceUuid(String),
    /// CarPlayAvailability (0x4300). If CarPlayStartSession is declared but the endpoint is
    /// not configured, provide it with [`Accessory::set_start_session`].
    CarPlayAvailability(CarPlayAvailability),
    /// CarPlayStartSession (0x4301) was sent.
    StartSessionSent,
    /// The metadata subscriptions were sent (the Start messages' IDs, e.g. 0x5000, 0x5200).
    UpdatesRequested {
        /// Message IDs sent.
        messages: Vec<u16>,
    },
    /// NowPlayingUpdate (0x5001): the changed media item and playback attributes. Merge
    /// into the current state with [`NowPlayingUpdate::merge`].
    NowPlaying(NowPlayingUpdate),
    /// Now Playing artwork arrived on the file transfer session.
    NowPlayingArtwork {
        /// The transfer, as named by
        /// [`MediaItemAttributes::artwork_file_transfer_identifier`].
        transfer_id: u8,
        /// The image as the app provided it (JPEG or PNG).
        data: Bytes,
    },
    /// A file other than artwork arrived on the file transfer session.
    FileReceived {
        /// Transfer identifier.
        transfer_id: u8,
        /// File type from the Setup datagram.
        file_type: Option<FileType>,
        /// The file.
        data: Bytes,
    },
    /// A file transfer failed; the device was told (Failure datagram).
    FileTransferFailed {
        /// Transfer identifier.
        transfer_id: u8,
        /// Why.
        reason: TransferFailure,
    },
    /// The device cancelled a file transfer.
    FileTransferCancelled {
        /// Transfer identifier.
        transfer_id: u8,
    },
    /// RouteGuidanceUpdate (0x5201): the changed route attributes. Merge into the current
    /// state with [`RouteGuidanceUpdate::merge`].
    RouteGuidance(RouteGuidanceUpdate),
    /// RouteGuidanceManeuverUpdate (0x5202): one maneuver, keyed by its index.
    RouteGuidanceManeuver(RouteGuidanceManeuverUpdate),
    /// LaneGuidanceInformation (0x5204): the lanes at one junction, keyed by its index.
    LaneGuidance(LaneGuidanceInformation),
    /// CallStateUpdate (0x4155): one call's changed attributes, keyed by its UUID.
    CallState(CallStateUpdate),
    /// CommunicationsUpdate (0x4158): changed signal, carrier and call capabilities.
    Communications(CommunicationsUpdate),
    /// PowerUpdate (0xAE01): changed battery and charging attributes.
    Power(PowerUpdate),
    /// A well-formed control message this accessory does not handle.
    Unhandled(Message),
    /// Something went wrong that the protocol run may survive.
    Error(ProtocolError),
}

/// What came of asking the device for its Wi-Fi network (RequestWiFiInformation, 0x5700).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DeviceWifiOutcome {
    /// It named its network (WiFiInformation, 0x5701, status 0). `problem` says why that
    /// network is not handed over, when it is not (the host's network is used instead).
    Answered {
        /// The device's SSID.
        ssid: String,
        /// Why the device's network does not qualify, if it does not.
        problem: Option<SharedNetworkError>,
    },
    /// The user declined (status 1).
    Declined,
    /// No network to share: status 2 or a status this does not know, a success without
    /// an SSID, or an answer that did not parse.
    Unavailable,
    /// No answer within [`DeviceWifiRequest::wait`]; the host's network is handed over. A
    /// later answer still counts, unless the application has set the network since
    /// ([`Accessory::set_wifi_credentials`]).
    TimedOut,
}

/// A problem during the protocol run, reported through [`AccessoryEvent::Error`].
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum ProtocolError {
    /// Control-session bytes did not parse as a message.
    #[error("unparsable control message: {0}")]
    Unparsable(MessageError),
    /// A message this accessory handles had unexpected parameters.
    #[error("malformed message {id:#06x}: {source}")]
    Malformed {
        /// Message identifier.
        id: u16,
        /// What was wrong.
        source: MessageError,
    },
    /// An outgoing message could not be encoded.
    #[error("cannot encode message {id:#06x}: {source}")]
    Encode {
        /// Message identifier.
        id: u16,
        /// What was wrong.
        source: MessageError,
    },
    /// The link refused an outgoing message.
    #[error("link refused message {id:#06x}: {source}")]
    Send {
        /// Message identifier.
        id: u16,
        /// What was wrong.
        source: SendError,
    },
    /// The coprocessor could not sign the challenge (for example, a wrong length).
    #[error("signing the authentication challenge failed: {0}")]
    Signing(String),
    /// The link refused a file transfer datagram.
    #[error("link refused a file transfer datagram: {0}")]
    FileTransferSend(SendError),
}

/// Progress of identification on the current link.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IdentificationState {
    /// No StartIdentification yet.
    NotStarted,
    /// IdentificationInformation sent, no verdict yet.
    Sent,
    /// Accepted (0x1D02).
    Accepted,
    /// Rejected (0x1D03) with no retry left.
    Rejected,
}

/// Progress of authentication on the current link.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AuthenticationState {
    /// No verdict yet.
    Pending,
    /// AuthenticationSucceeded (0xAA05).
    Succeeded,
    /// AuthenticationFailed (0xAA04).
    Failed,
}

/// What the retry after a rejection leaves out. Kept across link resets: it is what was
/// learned about this device.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
#[expect(
    clippy::struct_excessive_bools,
    reason = "independent things to leave out, combined freely"
)]
struct Reduction {
    /// Leave out VehicleInformationComponent (20) and ProductPlanUID (34).
    optional_components: bool,
    /// Leave 0x4300/0x4301 out of the message lists.
    start_session: bool,
    /// Leave every metadata subscription out.
    metadata: bool,
    /// Leave route guidance (messages and component 30) out.
    route_guidance: bool,
    /// Leave RequestWiFiInformation (0x5700) and WiFiInformation (0x5701) out, and do not
    /// ask.
    device_wifi: bool,
}

/// Shared-network mode: asking the device for its network on the current link.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
enum DeviceWifiState {
    /// Not asked, and no network chosen yet on this link.
    #[default]
    Idle,
    /// 0x5700 sent; 0x5703 and 0x4301 wait until the answer or this deadline.
    Waiting(Instant),
    /// The network to hand over is chosen.
    Settled,
}

/// Control-session state for one link.
#[derive(Debug, Clone, Default)]
#[expect(
    clippy::struct_excessive_bools,
    reason = "independent per-request flags, not a state machine in disguise"
)]
struct Session {
    identification: Option<IdentificationState>,
    identification_retried: bool,
    authentication: Option<AuthenticationState>,
    /// 0x5702 received and not answered yet.
    wifi_requested: bool,
    /// 0x5703 messages sent.
    wifi_sent: u32,
    /// The extra 0x5703 after 0x4E0E has been sent.
    wifi_resent: bool,
    /// 0x4300 received and not answered yet.
    start_session_requested: bool,
    /// The metadata subscriptions have been sent.
    updates_requested: bool,
    /// When to send 0x5200 again, and how many times it was resent; `None` once the phone
    /// sent route guidance (or route guidance is not subscribed).
    route_guidance_resend: Option<(Instant, u32)>,
    /// Shared-network mode: asking the device for its network.
    device_wifi: DeviceWifiState,
}

/// The accessory state machine. See the module docs.
pub struct Accessory {
    config: AccessoryConfig,
    coprocessor: Arc<dyn Coprocessor>,
    link: Link,
    control_session: u8,
    reassembler: Reassembler,
    /// The file transfer session declared in our link parameters, if any.
    file_transfer_session: Option<u8>,
    file_receiver: file_transfer::Receiver,
    session: Session,
    reduction: Reduction,
    /// The application set the access point ([`Accessory::set_wifi_credentials`]). In
    /// shared-network mode that network is final: the device is not asked, and its answer
    /// does not replace it. Kept across link resets, like the configuration.
    wifi_from_app: bool,
    events: VecDeque<AccessoryEvent>,
    /// The time given to the latest call, for timers started while handling input.
    now: Option<Instant>,
}

impl fmt::Debug for Accessory {
    // The configuration holds the Wi-Fi passphrase; keep it out of logs.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Accessory")
            .field("name", &self.config.name)
            .field("link", &self.link.state())
            .field("identification", &self.identification_state())
            .field("authentication", &self.authentication_state())
            .finish_non_exhaustive()
    }
}

impl Accessory {
    /// Creates an accessory with a random initial link sequence number. Nothing is sent
    /// until [`Accessory::start`].
    pub fn new(
        config: AccessoryConfig,
        coprocessor: Arc<dyn Coprocessor>,
        profile: LinkProfile,
    ) -> Result<Self, ConfigError> {
        let mut seed = [0u8; 1];
        OsRng.fill_bytes(&mut seed);
        Self::with_initial_seq(config, coprocessor, profile, seed[0])
    }

    /// Like [`Accessory::new`] with a fixed initial link sequence number.
    pub fn with_initial_seq(
        config: AccessoryConfig,
        coprocessor: Arc<dyn Coprocessor>,
        profile: LinkProfile,
        initial_seq: u8,
    ) -> Result<Self, ConfigError> {
        config.validate()?;
        let mut link_config = profile.link_config(initial_seq);
        if config.subscriptions.wants_artwork() {
            link_config.params = link_config.params.with_file_transfer();
        }
        let control_session = link_config
            .params
            .control_session()
            .map_or(CONTROL_SESSION_ID, |s| s.id);
        let file_transfer_session = link_config.params.file_transfer_session().map(|s| s.id);
        let accessory = Self {
            config,
            coprocessor,
            link: Link::new(link_config),
            control_session,
            reassembler: Reassembler::new(),
            file_transfer_session,
            file_receiver: file_transfer::Receiver::new(),
            session: Session::default(),
            reduction: Reduction::default(),
            wifi_from_app: false,
            events: VecDeque::new(),
            now: None,
        };
        // Fail early if identification cannot be encoded.
        accessory.identification().to_message()?.encode()?;
        Ok(accessory)
    }

    /// Opens the link: sends the detect sequence (and, for the zero-ACK profile, SYN).
    pub fn start(&mut self, now: Instant) {
        self.now = Some(now);
        self.link.start(now);
    }

    /// Feeds bytes received from the transport.
    pub fn handle_input(&mut self, data: &[u8], now: Instant) {
        self.now = Some(now);
        self.link.handle_input(data, now);
        self.drain_link();
    }

    /// Next chunk of bytes to write to the transport.
    pub fn poll_transmit(&mut self, now: Instant) -> Option<Bytes> {
        self.link.poll_transmit(now)
    }

    /// When [`Accessory::handle_timeout`] should next be called.
    pub fn poll_timeout(&self) -> Option<Instant> {
        let resend = self.session.route_guidance_resend.map(|(at, _)| at);
        let device_wifi = match self.session.device_wifi {
            DeviceWifiState::Waiting(deadline) => Some(deadline),
            DeviceWifiState::Idle | DeviceWifiState::Settled => None,
        };
        [self.link.poll_timeout(), resend, device_wifi]
            .into_iter()
            .flatten()
            .min()
    }

    /// Runs link timers (handshake retries, retransmissions), resends the route guidance
    /// subscription while the phone has sent none, and stops waiting for the device's Wi-Fi
    /// network at [`DeviceWifiRequest::wait`].
    pub fn handle_timeout(&mut self, now: Instant) {
        self.now = Some(now);
        self.link.handle_timeout(now);
        self.drain_link();
        if let DeviceWifiState::Waiting(deadline) = self.session.device_wifi
            && now >= deadline
        {
            debug!("no answer to RequestWiFiInformation; using the host's network");
            self.events
                .push_back(AccessoryEvent::DeviceWifi(DeviceWifiOutcome::TimedOut));
            let (chosen, _) = self.choose_shared_network(None);
            self.settle_shared_network(chosen);
            self.answer_wifi_request();
            self.answer_start_session_request();
        }
        if let Some((due, resent)) = self.session.route_guidance_resend
            && now >= due
        {
            let resent = resent + 1;
            let gap = if resent < ROUTE_GUIDANCE_FAST_RESENDS {
                ROUTE_GUIDANCE_RESEND_FAST
            } else {
                ROUTE_GUIDANCE_RESEND_SLOW
            };
            self.session.route_guidance_resend = Some((now + gap, resent));
            debug!(
                resent,
                "no route guidance from the phone yet; subscribing again"
            );
            self.send(
                &StartRouteGuidanceUpdates::for_component(ROUTE_GUIDANCE_COMPONENT_ID).to_message(),
            );
        }
    }

    /// Next event for the application.
    pub fn poll_event(&mut self) -> Option<AccessoryEvent> {
        self.events.pop_front()
    }

    /// Sets or replaces the access point. Answers a pending Wi-Fi request (0x5702) and,
    /// with the endpoint configured, a pending CarPlayAvailability (0x4300).
    ///
    /// In shared-network mode ([`AccessoryConfig::ask_device_for_wifi`]) this network is
    /// final: a wait for the device's answer to 0x5700 ends here, the device is not asked
    /// again, and its answer, if one still comes, does not replace it. If 0x5703 already
    /// went out on this link with another network, it goes out again with this one, as
    /// after a late answer from the device.
    pub fn set_wifi_credentials(
        &mut self,
        credentials: WifiCredentials,
    ) -> Result<(), ConfigError> {
        credentials.validate()?;
        // Shared-network mode: the device holds the network sent before.
        let resend = self.config.ask_device_for_wifi.is_some()
            && self.session.wifi_sent > 0
            && self.config.wifi.as_ref() != Some(&credentials);
        self.config.wifi = Some(credentials);
        self.wifi_from_app = true;
        if let DeviceWifiState::Waiting(_) = self.session.device_wifi {
            debug!("the application set the network; no longer waiting for the device's");
            self.session.device_wifi = DeviceWifiState::Settled;
        }
        if self.session.wifi_requested {
            self.answer_wifi_request();
        } else if resend {
            debug!("the application changed the network the device was given; sending it again");
            self.send_wifi();
        }
        self.answer_start_session_request();
        Ok(())
    }

    /// Sets or replaces the AirPlay endpoint. Answers a pending CarPlayAvailability
    /// (0x4300) once Wi-Fi credentials are known as well.
    pub fn set_start_session(&mut self, info: StartSessionInfo) -> Result<(), ConfigError> {
        info.validate()?;
        self.config.start_session = Some(info);
        self.answer_start_session_request();
        Ok(())
    }

    /// The current configuration.
    pub fn config(&self) -> &AccessoryConfig {
        &self.config
    }

    /// The underlying link's state.
    pub fn link_state(&self) -> LinkState {
        self.link.state()
    }

    /// Identification progress on the current link.
    pub fn identification_state(&self) -> IdentificationState {
        self.session
            .identification
            .unwrap_or(IdentificationState::NotStarted)
    }

    /// Authentication progress on the current link.
    pub fn authentication_state(&self) -> AuthenticationState {
        self.session
            .authentication
            .unwrap_or(AuthenticationState::Pending)
    }

    /// True while 0x4300/0x4301 are declared in identification.
    pub fn declares_start_session(&self) -> bool {
        self.config.declare_carplay_start_session && !self.reduction.start_session
    }

    /// True while 0x5700/0x5701 are declared in identification: shared-network mode with
    /// [`AccessoryConfig::ask_device_for_wifi`], and not dropped after a rejection.
    pub fn asks_device_for_wifi(&self) -> bool {
        self.config.ask_device_for_wifi.is_some() && !self.reduction.device_wifi
    }

    /// The metadata subscriptions in effect: the configured ones, less what a rejected
    /// identification dropped.
    pub fn subscriptions(&self) -> Subscriptions {
        if self.reduction.metadata {
            return Subscriptions::NONE;
        }
        let mut subscriptions = self.config.subscriptions;
        if self.reduction.route_guidance {
            subscriptions.route_guidance = false;
        }
        // Artwork also needs the file transfer session, fixed when the link was created.
        subscriptions.now_playing_artwork =
            subscriptions.wants_artwork() && self.file_transfer_session.is_some();
        subscriptions
    }

    /// The identification this accessory currently sends.
    ///
    /// The message lists name the messages exchanged after identification: sent
    /// `[0x5703, 0x4301]`, received `[0x5702, 0x4E0D, 0x4E0E, 0x4300, 0x4E09, 0x4E0A,
    /// 0x4E0B, 0x4E0C]` (the 0x4300/0x4301 pair only while
    /// [`Accessory::declares_start_session`]; 0x5700 after 0x5703 and 0x5701 after 0x5702
    /// while [`Accessory::asks_device_for_wifi`]), then for each subscription in
    /// [`Accessory::subscriptions`] its Start and Stop messages (sent) and its updates
    /// (received): Now Playing 0x5000/0x5002 and 0x5001; route guidance 0x5200/0x5203 and
    /// 0x5201, 0x5202, 0x5204 (plus the route guidance display component, parameter 30);
    /// call state 0x4154/0x4156 and 0x4155; communications 0x4157/0x4159 and 0x4158; power
    /// 0xAE00/0xAE02 and 0xAE01. Identification and authentication messages themselves are
    /// not listed: listing the 0xAAxx messages is optional.
    pub fn identification(&self) -> IdentificationInformation {
        let declare_start_session = self.declares_start_session();
        let mut messages_sent = vec![msg::ACCESSORY_WIFI_CONFIGURATION_INFORMATION];
        let mut messages_received = vec![msg::REQUEST_ACCESSORY_WIFI_CONFIGURATION_INFORMATION];
        if self.asks_device_for_wifi() {
            messages_sent.push(msg::REQUEST_WIFI_INFORMATION);
            messages_received.push(msg::WIFI_INFORMATION);
        }
        messages_received.extend([
            msg::WIRELESS_CARPLAY_UPDATE,
            msg::DEVICE_TRANSPORT_IDENTIFIER_NOTIFICATION,
        ]);
        if declare_start_session {
            messages_sent.push(msg::CARPLAY_START_SESSION);
            messages_received.push(msg::CARPLAY_AVAILABILITY);
        }
        messages_received.extend([
            msg::DEVICE_INFORMATION_UPDATE,
            msg::DEVICE_LANGUAGE_UPDATE,
            msg::DEVICE_TIME_UPDATE,
            msg::DEVICE_UUID_UPDATE,
        ]);
        let subscriptions = self.subscriptions();
        for (wanted, sent, received) in [
            (
                subscriptions.now_playing,
                &[
                    msg::START_NOW_PLAYING_UPDATES,
                    msg::STOP_NOW_PLAYING_UPDATES,
                ][..],
                &[msg::NOW_PLAYING_UPDATE][..],
            ),
            (
                subscriptions.route_guidance,
                &[
                    msg::START_ROUTE_GUIDANCE_UPDATES,
                    msg::STOP_ROUTE_GUIDANCE_UPDATES,
                ][..],
                &[
                    msg::ROUTE_GUIDANCE_UPDATE,
                    msg::ROUTE_GUIDANCE_MANEUVER_UPDATE,
                    msg::LANE_GUIDANCE_INFORMATION,
                ][..],
            ),
            (
                subscriptions.call_state,
                &[msg::START_CALL_STATE_UPDATES, msg::STOP_CALL_STATE_UPDATES][..],
                &[msg::CALL_STATE_UPDATE][..],
            ),
            (
                subscriptions.communications,
                &[
                    msg::START_COMMUNICATIONS_UPDATES,
                    msg::STOP_COMMUNICATIONS_UPDATES,
                ][..],
                &[msg::COMMUNICATIONS_UPDATE][..],
            ),
            (
                subscriptions.power,
                &[msg::START_POWER_UPDATES, msg::STOP_POWER_UPDATES][..],
                &[msg::POWER_UPDATE][..],
            ),
        ] {
            if wanted {
                messages_sent.extend_from_slice(sent);
                messages_received.extend_from_slice(received);
            }
        }
        let route_guidance_displays = if subscriptions.route_guidance {
            vec![RouteGuidanceDisplayComponent {
                identifier: ROUTE_GUIDANCE_COMPONENT_ID,
                name: ROUTE_GUIDANCE_COMPONENT_NAME.to_owned(),
                max_current_road_name_length: Some(ROUTE_GUIDANCE_MAX_TEXT_LENGTH),
                max_destination_name_length: Some(ROUTE_GUIDANCE_MAX_TEXT_LENGTH),
                max_after_maneuver_road_name_length: Some(ROUTE_GUIDANCE_MAX_TEXT_LENGTH),
                max_maneuver_description_length: Some(ROUTE_GUIDANCE_MAX_TEXT_LENGTH),
                max_guidance_maneuver_storage_capacity: Some(ROUTE_GUIDANCE_STORAGE_CAPACITY),
                max_lane_guidance_description_length: Some(ROUTE_GUIDANCE_MAX_TEXT_LENGTH),
                max_lane_guidance_storage_capacity: Some(ROUTE_GUIDANCE_STORAGE_CAPACITY),
            }]
        } else {
            Vec::new()
        };
        let with_optional = !self.reduction.optional_components;
        let wireless_name = self
            .config
            .wireless_transport_name
            .clone()
            .or_else(|| self.config.wifi.as_ref().map(|wifi| wifi.ssid.clone()))
            .unwrap_or_else(|| DEFAULT_WIRELESS_COMPONENT_NAME.to_owned());
        IdentificationInformation {
            name: self.config.name.clone(),
            model_identifier: self.config.model_identifier.clone(),
            manufacturer: self.config.manufacturer.clone(),
            serial_number: self.config.serial_number.clone(),
            firmware_version: self.config.firmware_version.clone(),
            hardware_version: self.config.hardware_version.clone(),
            messages_sent,
            messages_received,
            power_providing_capability: PowerProvidingCapability::None,
            maximum_current_drawn_ma: 0,
            current_language: self.config.current_language.clone(),
            supported_languages: self.config.supported_languages.clone(),
            bluetooth_transport: Some(BluetoothTransportComponent {
                identifier: BLUETOOTH_COMPONENT_ID,
                name: BLUETOOTH_COMPONENT_NAME.to_owned(),
                supports_iap2: true,
                mac_address: self.config.bluetooth_address,
            }),
            vehicle_information: self.config.vehicle.as_ref().filter(|_| with_optional).map(
                |vehicle| VehicleInformationComponent {
                    identifier: VEHICLE_INFORMATION_COMPONENT_ID,
                    name: vehicle.name.clone(),
                    engine_types: vehicle.engine_types.clone(),
                    display_name: vehicle.display_name.clone(),
                },
            ),
            wireless_carplay_transport: Some(WirelessCarPlayTransportComponent {
                identifier: WIRELESS_CARPLAY_COMPONENT_ID,
                name: wireless_name,
                supports_iap2: true,
                supports_carplay: true,
            }),
            route_guidance_displays,
            product_plan_uid: self
                .config
                .product_plan_uid
                .clone()
                .filter(|_| with_optional),
            other_params: Vec::new(),
        }
    }

    fn drain_link(&mut self) {
        let events: Vec<LinkEvent> = std::iter::from_fn(|| self.link.poll_event()).collect();
        // The link has taken in all of the input before its events are read, so data ahead
        // of a reset among them came on the link the device gave up: an answer to it would
        // go out on the new link, before the device asks for anything there.
        let current = events
            .iter()
            .rposition(|event| matches!(event, LinkEvent::PeerReset))
            .unwrap_or(0);
        for (index, event) in events.into_iter().enumerate() {
            match event {
                LinkEvent::Data { session_id, .. } if index < current => {
                    debug!(session_id, "dropping data from before the link reset");
                }
                LinkEvent::Connected(params) => {
                    self.events.push_back(AccessoryEvent::LinkConnected(params));
                }
                LinkEvent::Data {
                    session_id,
                    payload,
                } => {
                    if session_id == self.control_session {
                        self.reassembler.push(&payload);
                        while let Some(result) = self.reassembler.next_message() {
                            match result {
                                Ok(message) => self.on_message(&message),
                                Err(err) => self.error(ProtocolError::Unparsable(err)),
                            }
                        }
                    } else if Some(session_id) == self.file_transfer_session {
                        self.on_file_transfer(&payload);
                    } else {
                        trace!(session_id, "ignoring data on an undeclared session");
                    }
                }
                LinkEvent::PeerReset => {
                    self.reassembler.clear();
                    self.file_receiver.clear();
                    self.session = Session::default();
                    self.events.push_back(AccessoryEvent::LinkReset);
                }
                LinkEvent::Failed(reason) => {
                    self.events.push_back(AccessoryEvent::LinkFailed(reason));
                }
            }
        }
    }

    fn on_message(&mut self, message: &Message) {
        debug!(
            id = format_args!("{:#06x}", message.id),
            "rx control message"
        );
        if let Err(source) = self.dispatch(message) {
            self.error(ProtocolError::Malformed {
                id: message.id,
                source,
            });
        }
    }

    fn dispatch(&mut self, message: &Message) -> Result<(), MessageError> {
        match message.id {
            msg::START_IDENTIFICATION => self.send_identification(),
            msg::IDENTIFICATION_ACCEPTED => {
                self.session.identification = Some(IdentificationState::Accepted);
                self.events
                    .push_back(AccessoryEvent::IdentificationAccepted);
                self.request_updates();
                self.ask_device_for_wifi_when_ready();
            }
            msg::IDENTIFICATION_REJECTED => {
                let rejected = IdentificationRejected::from_message(message)?.rejected;
                self.on_identification_rejected(rejected);
            }
            msg::REQUEST_AUTHENTICATION_CERTIFICATE => {
                let certificate = Bytes::copy_from_slice(self.coprocessor.certificate());
                self.send(&AuthenticationCertificate { certificate }.to_message());
            }
            msg::REQUEST_AUTHENTICATION_CHALLENGE_RESPONSE => {
                let challenge = AuthenticationChallenge::from_message(message)?.challenge;
                // The challenge is the digest: sign it as-is, no further hashing.
                match self.coprocessor.sign_digest(&challenge) {
                    Ok(signature) => self.send(
                        &AuthenticationResponse {
                            response: Bytes::from(signature),
                        }
                        .to_message(),
                    ),
                    Err(err) => self.error(ProtocolError::Signing(err.to_string())),
                }
            }
            msg::AUTHENTICATION_SUCCEEDED => {
                self.session.authentication = Some(AuthenticationState::Succeeded);
                self.events
                    .push_back(AccessoryEvent::AuthenticationSucceeded);
                self.request_updates();
                self.ask_device_for_wifi_when_ready();
            }
            msg::AUTHENTICATION_FAILED => {
                self.session.authentication = Some(AuthenticationState::Failed);
                self.events.push_back(AccessoryEvent::AuthenticationFailed);
            }
            msg::REQUEST_ACCESSORY_WIFI_CONFIGURATION_INFORMATION => {
                self.session.wifi_requested = true;
                self.events
                    .push_back(AccessoryEvent::WifiCredentialsRequested);
                self.answer_wifi_request();
            }
            msg::WIFI_INFORMATION if self.config.ask_device_for_wifi.is_some() => {
                let answer = WifiInformation::from_message(message);
                self.on_device_wifi(answer.as_ref().ok());
                answer?;
            }
            msg::WIRELESS_CARPLAY_UPDATE => {
                let update = WirelessCarPlayUpdate::from_message(message)?;
                self.events
                    .push_back(AccessoryEvent::WirelessCarPlayAvailable(update.available));
            }
            msg::DEVICE_TRANSPORT_IDENTIFIER_NOTIFICATION => {
                let ids = DeviceTransportIdentifiers::from_message(message)?;
                self.events
                    .push_back(AccessoryEvent::DeviceTransportIdentifiers {
                        bluetooth: ids.bluetooth,
                        usb: ids.usb,
                    });
                // The access point goes out once more at this point.
                if self.session.wifi_sent > 0 && !self.session.wifi_resent {
                    self.session.wifi_resent = true;
                    self.send_wifi();
                }
            }
            msg::DEVICE_INFORMATION_UPDATE => {
                let update = DeviceInformationUpdate::from_message(message)?;
                self.events
                    .push_back(AccessoryEvent::DeviceName(update.name));
            }
            msg::DEVICE_LANGUAGE_UPDATE => {
                let update = DeviceLanguageUpdate::from_message(message)?;
                self.events
                    .push_back(AccessoryEvent::DeviceLanguage(update.language));
            }
            msg::DEVICE_TIME_UPDATE => {
                let update = DeviceTimeUpdate::from_message(message)?;
                self.events.push_back(AccessoryEvent::DeviceTime(update));
            }
            msg::DEVICE_UUID_UPDATE => {
                let update = DeviceUuidUpdate::from_message(message)?;
                self.events
                    .push_back(AccessoryEvent::DeviceUuid(update.uuid));
            }
            msg::CARPLAY_AVAILABILITY => {
                let availability = CarPlayAvailability::from_message(message)?;
                self.events
                    .push_back(AccessoryEvent::CarPlayAvailability(availability));
                if self.declares_start_session() {
                    self.session.start_session_requested = true;
                    self.answer_start_session_request();
                }
            }
            msg::NOW_PLAYING_UPDATE => {
                let update = NowPlayingUpdate::from_message(message)?;
                self.events.push_back(AccessoryEvent::NowPlaying(update));
            }
            msg::ROUTE_GUIDANCE_UPDATE => {
                self.session.route_guidance_resend = None;
                let update = RouteGuidanceUpdate::from_message(message)?;
                self.events.push_back(AccessoryEvent::RouteGuidance(update));
            }
            msg::ROUTE_GUIDANCE_MANEUVER_UPDATE => {
                self.session.route_guidance_resend = None;
                let update = RouteGuidanceManeuverUpdate::from_message(message)?;
                self.events
                    .push_back(AccessoryEvent::RouteGuidanceManeuver(update));
            }
            msg::LANE_GUIDANCE_INFORMATION => {
                self.session.route_guidance_resend = None;
                let update = LaneGuidanceInformation::from_message(message)?;
                self.events.push_back(AccessoryEvent::LaneGuidance(update));
            }
            msg::CALL_STATE_UPDATE => {
                let update = CallStateUpdate::from_message(message)?;
                self.events.push_back(AccessoryEvent::CallState(update));
            }
            msg::COMMUNICATIONS_UPDATE => {
                let update = CommunicationsUpdate::from_message(message)?;
                self.events
                    .push_back(AccessoryEvent::Communications(update));
            }
            msg::POWER_UPDATE => {
                let update = PowerUpdate::from_message(message)?;
                self.events.push_back(AccessoryEvent::Power(update));
            }
            _ => self
                .events
                .push_back(AccessoryEvent::Unhandled(message.clone())),
        }
        Ok(())
    }

    /// Sends the metadata subscriptions once identification is accepted and authentication
    /// has succeeded, once per link session.
    fn request_updates(&mut self) {
        if self.session.updates_requested
            || self.identification_state() != IdentificationState::Accepted
            || self.authentication_state() != AuthenticationState::Succeeded
        {
            return;
        }
        self.session.updates_requested = true;
        let subscriptions = self.subscriptions();
        let mut messages = Vec::new();
        if subscriptions.now_playing {
            match StartNowPlayingUpdates::standard(subscriptions.now_playing_artwork).to_message() {
                Ok(message) => messages.push(message),
                Err(source) => self.error(ProtocolError::Encode {
                    id: msg::START_NOW_PLAYING_UPDATES,
                    source,
                }),
            }
        }
        if subscriptions.route_guidance {
            messages.push(
                StartRouteGuidanceUpdates::for_component(ROUTE_GUIDANCE_COMPONENT_ID).to_message(),
            );
            self.session.route_guidance_resend =
                self.now.map(|now| (now + ROUTE_GUIDANCE_RESEND_FAST, 0));
        }
        for (wanted, subscription) in [
            (
                subscriptions.call_state,
                AttributeSubscription::call_state(),
            ),
            (
                subscriptions.communications,
                AttributeSubscription::communications(),
            ),
            (subscriptions.power, AttributeSubscription::power()),
        ] {
            if wanted {
                messages.push(subscription.to_message());
            }
        }
        if messages.is_empty() {
            return;
        }
        for message in &messages {
            self.send(message);
        }
        self.events.push_back(AccessoryEvent::UpdatesRequested {
            messages: messages.iter().map(|message| message.id).collect(),
        });
    }

    /// Handles one datagram on the file transfer session.
    fn on_file_transfer(&mut self, datagram: &[u8]) {
        let outcome = self.file_receiver.handle(datagram);
        if let (Some(reply), Some(session)) = (outcome.reply, self.file_transfer_session)
            && let Err(err) = self.link.send(session, reply.encode())
        {
            self.error(ProtocolError::FileTransferSend(err));
        }
        let event = match outcome.event {
            None => return,
            Some(TransferEvent::Completed {
                transfer_id,
                file_type: None | Some(FileType::NowPlayingArtwork),
                data,
            }) => AccessoryEvent::NowPlayingArtwork { transfer_id, data },
            Some(TransferEvent::Completed {
                transfer_id,
                file_type,
                data,
            }) => AccessoryEvent::FileReceived {
                transfer_id,
                file_type,
                data,
            },
            Some(TransferEvent::Failed {
                transfer_id,
                reason,
            }) => AccessoryEvent::FileTransferFailed {
                transfer_id,
                reason,
            },
            Some(TransferEvent::Cancelled { transfer_id }) => {
                AccessoryEvent::FileTransferCancelled { transfer_id }
            }
        };
        self.events.push_back(event);
    }

    fn send_identification(&mut self) {
        self.session.identification = Some(IdentificationState::Sent);
        let reduced = self.reduction != Reduction::default();
        match self.identification().to_message() {
            Ok(message) => self.send(&message),
            Err(source) => self.error(ProtocolError::Encode {
                id: msg::IDENTIFICATION_INFORMATION,
                source,
            }),
        }
        self.events
            .push_back(AccessoryEvent::IdentificationSent { reduced });
    }

    /// Retries once without the optional components, without 0x4300/0x4301, 0x5700/0x5701
    /// and every metadata subscription when the message lists were rejected, and without route
    /// guidance when its component was, if that changes anything.
    fn on_identification_rejected(&mut self, rejected: Vec<u16>) {
        let mut retrying = false;
        if !self.session.identification_retried {
            let before = self.identification();
            let previous = self.reduction;
            self.reduction.optional_components = true;
            if rejected.iter().any(|&id| {
                id == ident_param::MESSAGES_SENT_BY_ACCESSORY
                    || id == ident_param::MESSAGES_RECEIVED_FROM_DEVICE
            }) {
                self.reduction.start_session = true;
                self.reduction.metadata = true;
                self.reduction.device_wifi = true;
            }
            if rejected.contains(&ident_param::ROUTE_GUIDANCE_DISPLAY_COMPONENT) {
                self.reduction.route_guidance = true;
            }
            if self.identification() == before {
                self.reduction = previous;
            } else {
                retrying = true;
            }
        }
        warn!(?rejected, retrying, "identification rejected");
        self.events
            .push_back(AccessoryEvent::IdentificationRejected { rejected, retrying });
        if retrying {
            self.session.identification_retried = true;
            self.send_identification();
        } else {
            self.session.identification = Some(IdentificationState::Rejected);
        }
    }

    fn answer_wifi_request(&mut self) {
        if self.session.wifi_requested && self.device_wifi_settled() && self.config.wifi.is_some() {
            self.session.wifi_requested = false;
            self.send_wifi();
        }
    }

    /// Shared-network mode: sends RequestWiFiInformation (0x5700) once identification is
    /// accepted and authentication has succeeded, once per link.
    fn ask_device_for_wifi_when_ready(&mut self) {
        if self.identification_state() == IdentificationState::Accepted
            && self.authentication_state() == AuthenticationState::Succeeded
        {
            self.ask_device_for_wifi();
        }
    }

    fn ask_device_for_wifi(&mut self) {
        if !self.asks_device_for_wifi()
            || self.wifi_from_app
            || self.session.device_wifi != DeviceWifiState::Idle
        {
            return;
        }
        let (Some(now), Some(request)) = (self.now, &self.config.ask_device_for_wifi) else {
            return;
        };
        let deadline = now + request.wait;
        self.send(&RequestWifiInformation.to_message());
        self.session.device_wifi = DeviceWifiState::Waiting(deadline);
        self.events.push_back(AccessoryEvent::DeviceWifiRequested);
    }

    /// Whether the network to hand over is known. Without
    /// [`AccessoryConfig::ask_device_for_wifi`], or once the application set it, always;
    /// otherwise asks the device if that has not happened on this link (and is not
    /// dropped), else chooses from the host.
    fn device_wifi_settled(&mut self) -> bool {
        if self.config.ask_device_for_wifi.is_none() || self.wifi_from_app {
            return true;
        }
        if self.session.device_wifi == DeviceWifiState::Idle {
            self.ask_device_for_wifi();
        }
        match self.session.device_wifi {
            DeviceWifiState::Settled => true,
            DeviceWifiState::Waiting(_) => false,
            DeviceWifiState::Idle => {
                let (chosen, _) = self.choose_shared_network(None);
                self.settle_shared_network(chosen);
                true
            }
        }
    }

    /// Handles WiFiInformation (0x5701); `None` when it did not parse.
    fn on_device_wifi(&mut self, answer: Option<&WifiInformation>) {
        let device = answer.and_then(DeviceNetwork::from_wifi_information);
        let (chosen, problem) = self.choose_shared_network(device.as_ref());
        let outcome = match (&device, answer.map(|answer| answer.status)) {
            (Some(device), _) => DeviceWifiOutcome::Answered {
                ssid: device.ssid.clone(),
                problem: problem.clone(),
            },
            (None, Some(WifiInformationStatus::UserDeclined)) => DeviceWifiOutcome::Declined,
            (None, _) => DeviceWifiOutcome::Unavailable,
        };
        debug!(?outcome, "the device answered RequestWiFiInformation");
        self.events.push_back(AccessoryEvent::DeviceWifi(outcome));
        if self.wifi_from_app {
            debug!("the application set the network; the device's answer does not replace it");
            return;
        }
        if self.session.device_wifi != DeviceWifiState::Settled {
            self.settle_shared_network(chosen);
            self.answer_wifi_request();
            self.answer_start_session_request();
            return;
        }
        // After the wait: only a network from the device replaces the one handed over.
        if device.is_none() || problem.is_some() {
            return;
        }
        let Ok(network) = chosen else {
            return;
        };
        if self.config.wifi.as_ref() == Some(&network.wifi_credentials()) {
            return;
        }
        self.settle_shared_network(Ok(network));
        // Requests left waiting because no network qualified before are answered now.
        if self.session.wifi_requested {
            self.answer_wifi_request();
        } else if self.session.wifi_sent > 0 {
            self.send_wifi();
        }
        self.answer_start_session_request();
    }

    /// The network to hand over in shared-network mode: the device's, if it named one that
    /// qualifies, else the host's; without a passphrase if only that is missing. Also
    /// returns why the device's network does not qualify, if it does not.
    fn choose_shared_network(
        &self,
        device: Option<&DeviceNetwork>,
    ) -> (
        Result<SharedNetwork, SharedNetworkError>,
        Option<SharedNetworkError>,
    ) {
        let Some(request) = &self.config.ask_device_for_wifi else {
            return (Err(SharedNetworkError::NoSsid), None);
        };
        let host = &request.host;
        let from_device = device.map(|device| {
            without_passphrase_if_needed(&request.settings, |settings| {
                SharedNetwork::select_with_device(host, settings, device)
            })
        });
        match from_device {
            Some(Ok(network)) => (Ok(network), None),
            Some(Err(problem)) => (
                without_passphrase_if_needed(&request.settings, |settings| {
                    SharedNetwork::select(host, settings)
                }),
                Some(problem),
            ),
            None => (
                without_passphrase_if_needed(&request.settings, |settings| {
                    SharedNetwork::select(host, settings)
                }),
                None,
            ),
        }
    }

    /// Hands over `chosen` from now on (a network that does not qualify keeps
    /// [`AccessoryConfig::wifi`] as it is).
    fn settle_shared_network(&mut self, chosen: Result<SharedNetwork, SharedNetworkError>) {
        self.session.device_wifi = DeviceWifiState::Settled;
        match &chosen {
            Ok(network) => self.config.wifi = Some(network.wifi_credentials()),
            Err(err) => warn!(%err, "no shared network qualifies"),
        }
        self.events.push_back(AccessoryEvent::SharedNetwork(chosen));
    }

    fn send_wifi(&mut self) {
        let Some(wifi) = &self.config.wifi else {
            return;
        };
        let message = AccessoryWifiConfiguration {
            ssid: wifi.ssid.clone(),
            passphrase: wifi.passphrase.clone(),
            security_type: WifiSecurityType::WpaPersonal,
            channel: Some(wifi.channel),
        }
        .to_message();
        self.send(&message);
        self.session.wifi_sent += 1;
        self.events.push_back(AccessoryEvent::WifiCredentialsSent);
    }

    fn answer_start_session_request(&mut self) {
        if !self.session.start_session_requested
            || !self.declares_start_session()
            || !self.device_wifi_settled()
        {
            return;
        }
        let (Some(wifi), Some(info)) = (&self.config.wifi, &self.config.start_session) else {
            return;
        };
        let start = CarPlayStartSession {
            wireless: Some(WirelessSessionEndpoint {
                ssid: wifi.ssid.clone(),
                passphrase: wifi.passphrase.clone(),
                channel: Some(wifi.channel),
                ip_addresses: info.ip_addresses.iter().map(ToString::to_string).collect(),
                security_type: wifi.security.start_session_value(),
            }),
            port: u32::from(info.port),
            device_identifier: info.device_id.clone(),
            public_key: lower_hex(&info.public_key),
            source_version: info.source_version.clone(),
            sdk_version: info.sdk_version.clone(),
            supports_mutual_authentication: info.supports_mutual_authentication,
        };
        self.session.start_session_requested = false;
        match start.to_message() {
            Ok(message) => {
                self.send(&message);
                self.events.push_back(AccessoryEvent::StartSessionSent);
            }
            Err(source) => self.error(ProtocolError::Encode {
                id: msg::CARPLAY_START_SESSION,
                source,
            }),
        }
    }

    /// Encodes `message` and queues it on the control session, split to the link's
    /// payload limit.
    fn send(&mut self, message: &Message) {
        trace!(
            id = format_args!("{:#06x}", message.id),
            "tx control message"
        );
        let bytes = match message.encode() {
            Ok(bytes) => bytes,
            Err(source) => {
                self.error(ProtocolError::Encode {
                    id: message.id,
                    source,
                });
                return;
            }
        };
        for piece in split_for_link(bytes, self.link.max_payload_len()) {
            if let Err(source) = self.link.send(self.control_session, piece) {
                self.error(ProtocolError::Send {
                    id: message.id,
                    source,
                });
                return;
            }
        }
    }

    fn error(&mut self, error: ProtocolError) {
        warn!(%error, "iAP2 accessory");
        self.events.push_back(AccessoryEvent::Error(error));
    }
}

/// `select`, and again with [`SharedSettings::allow_unknown_passphrase`] if only the
/// passphrase is missing.
fn without_passphrase_if_needed(
    settings: &SharedSettings,
    select: impl Fn(&SharedSettings) -> Result<SharedNetwork, SharedNetworkError>,
) -> Result<SharedNetwork, SharedNetworkError> {
    match select(settings) {
        Err(SharedNetworkError::NoPassphrase(_)) if !settings.allow_unknown_passphrase => {
            select(&SharedSettings {
                allow_unknown_passphrase: true,
                ..settings.clone()
            })
        }
        other => other,
    }
}

fn lower_hex(bytes: &[u8]) -> String {
    use fmt::Write as _;
    bytes
        .iter()
        .fold(String::with_capacity(bytes.len() * 2), |mut out, b| {
            // Writing to a String cannot fail.
            let _ = write!(out, "{b:02x}");
            out
        })
}
