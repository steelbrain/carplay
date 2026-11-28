//! Accessory configuration: identification strings, Wi-Fi credentials, the CarPlay
//! start-session endpoint and the metadata subscriptions.

use std::fmt;
use std::net::IpAddr;
use std::time::Duration;

use crate::control::identification::EngineType;
use crate::link::LinkConfig;
use crate::shared_network::{HostNetwork, SharedSettings};

/// How long the accessory waits for the device's answer to RequestWiFiInformation (0x5700)
/// before it hands over the host's network instead ([`DeviceWifiRequest::wait`]).
pub const DEVICE_WIFI_WAIT: Duration = Duration::from_secs(5);

/// Shared-network mode: ask the device for the Wi-Fi network it is on, and hand that
/// network back in 0x5703 and 0x4301 ([`AccessoryConfig::ask_device_for_wifi`]).
///
/// - Identification declares RequestWiFiInformation (0x5700, sent) and WiFiInformation
///   (0x5701, received). They are optional: when the device rejects the message lists,
///   the retry leaves them out (with 0x4300/0x4301 and the metadata subscriptions), and the
///   host's network is handed over without asking.
/// - 0x5700 goes out once identification is accepted and authentication has succeeded, or
///   when the device asks for the network (0x5702) or the endpoint (0x4300) first. Answers
///   to 0x5702 and 0x4300 wait for the device's answer, up to [`DeviceWifiRequest::wait`].
/// - iOS asks the user whether to share the Wi-Fi network with the accessory, so the
///   answer may take as long as the user does, or be a refusal. Ask only when the host
///   lacks the network's name or password.
/// - The network handed over: [`SharedNetwork::select_with_device`] with the device's
///   answer; if the device declined, did not answer in time, or named a network that does
///   not qualify, [`SharedNetwork::select`] with `host` and `settings`; in either case, if
///   only the passphrase is missing, the same with
///   [`SharedSettings::allow_unknown_passphrase`] (an empty passphrase). If no network
///   qualifies, [`AccessoryConfig::wifi`] is used if set; otherwise 0x5702 stays
///   unanswered. An answer that comes after the wait still replaces the network if it
///   qualifies: 0x5703 goes out again if it was already sent, and a 0x5702 or 0x4300 left
///   unanswered is answered with it.
/// - A network the application sets with
///   [`Accessory::set_wifi_credentials`](crate::accessory::Accessory::set_wifi_credentials)
///   is final: it ends the wait and answers a waiting 0x5702 and 0x4300, 0x5703 goes out
///   again with it if another network was already sent, the device is not asked after it,
///   and the device's answer no longer replaces it.
/// - [`AccessoryEvent::DeviceWifiRequested`](crate::accessory::AccessoryEvent::DeviceWifiRequested),
///   [`AccessoryEvent::DeviceWifi`](crate::accessory::AccessoryEvent::DeviceWifi) and
///   [`AccessoryEvent::SharedNetwork`](crate::accessory::AccessoryEvent::SharedNetwork) say
///   what happened.
///
/// No real iPhone has been seen answering 0x5700; 0x5701 is described with two layouts,
/// and [`WifiInformation`](crate::control::wifi::WifiInformation) reads both.
///
/// [`SharedNetwork::select`]: crate::shared_network::SharedNetwork::select
/// [`SharedNetwork::select_with_device`]: crate::shared_network::SharedNetwork::select_with_device
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DeviceWifiRequest {
    /// What the host knows of the network it is on.
    pub host: HostNetwork,
    /// What the user set.
    pub settings: SharedSettings,
    /// How long to wait for the answer (0x5701) before using the host's network.
    pub wait: Duration,
}

impl DeviceWifiRequest {
    /// A request that waits [`DEVICE_WIFI_WAIT`].
    pub fn new(host: HostNetwork, settings: SharedSettings) -> Self {
        Self {
            host,
            settings,
            wait: DEVICE_WIFI_WAIT,
        }
    }
}

/// Which iAP2 link profile the accessory runs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LinkProfile {
    /// iAP2 over Bluetooth RFCOMM: [`LinkConfig::bluetooth_accessory`].
    Bluetooth,
    /// iAP2 tunnelled inside an AirPlay stream: [`LinkConfig::zero_ack_accessory`].
    ZeroAck,
}

impl LinkProfile {
    /// The link configuration for this profile.
    pub fn link_config(self, initial_seq: u8) -> LinkConfig {
        match self {
            Self::Bluetooth => LinkConfig::bluetooth_accessory(initial_seq),
            Self::ZeroAck => LinkConfig::zero_ack_accessory(initial_seq),
        }
    }
}

/// Vehicle information sent as the optional 0x1D01 VehicleInformationComponent (20).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VehicleInfo {
    /// Component name.
    pub name: String,
    /// Display name.
    pub display_name: Option<String>,
    /// Engine types.
    pub engine_types: Vec<EngineType>,
}

/// The metadata the accessory asks the device for once identification is accepted and
/// authentication has succeeded. [`Subscriptions::default`] asks for everything; turn a
/// field off to leave that family out of identification and never request it.
///
/// If the device rejects identification naming the message lists (0x1D01 parameters 6 or
/// 7) the accessory retries once without any of these; if it names the route guidance
/// component (30) it retries without route guidance.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[expect(
    clippy::struct_excessive_bools,
    reason = "independent on/off switches, one per message family"
)]
pub struct Subscriptions {
    /// Now Playing (0x5000/0x5001/0x5002).
    pub now_playing: bool,
    /// Now Playing artwork: the artwork attribute (26) and a file transfer session on the
    /// link. Needs [`Subscriptions::now_playing`].
    pub now_playing_artwork: bool,
    /// Route guidance (0x5200-0x5204) and its display component (0x1D01 parameter 30).
    pub route_guidance: bool,
    /// Call state (0x4154/0x4155/0x4156).
    pub call_state: bool,
    /// Communications (0x4157/0x4158/0x4159): signal, carrier, call capabilities.
    pub communications: bool,
    /// Power (0xAE00/0xAE01/0xAE02): the device's battery and charging state.
    pub power: bool,
}

impl Subscriptions {
    /// Every subscription on.
    pub const ALL: Self = Self {
        now_playing: true,
        now_playing_artwork: true,
        route_guidance: true,
        call_state: true,
        communications: true,
        power: true,
    };

    /// No subscription: the identification of the bootstrap alone.
    pub const NONE: Self = Self {
        now_playing: false,
        now_playing_artwork: false,
        route_guidance: false,
        call_state: false,
        communications: false,
        power: false,
    };

    /// True if artwork is wanted (it needs Now Playing).
    pub const fn wants_artwork(self) -> bool {
        self.now_playing && self.now_playing_artwork
    }
}

impl Default for Subscriptions {
    fn default() -> Self {
        Self::ALL
    }
}

/// Security of the accessory's access point.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WifiSecurity {
    /// WPA2-PSK.
    Wpa2Personal,
    /// WPA2/WPA3 transition mode.
    Wpa3Transition,
    /// WPA3-SAE only.
    Wpa3Only,
}

impl WifiSecurity {
    /// The CarPlayStartSession (0x4301) wireless security value: omitted for WPA2, 3 for
    /// WPA3 transition, 4 for WPA3 only.
    pub const fn start_session_value(self) -> Option<u8> {
        match self {
            Self::Wpa2Personal => None,
            Self::Wpa3Transition => Some(3),
            Self::Wpa3Only => Some(4),
        }
    }
}

/// The accessory's access point, handed to the device in 0x5703 (and 0x4301).
///
/// `Debug` output leaves the passphrase out.
#[derive(Clone, PartialEq, Eq)]
pub struct WifiCredentials {
    /// SSID, 1 to 32 bytes.
    pub ssid: String,
    /// Passphrase.
    pub passphrase: String,
    /// Channel.
    pub channel: u8,
    /// Security. 0x5703 always says "WPA/WPA2 Personal" (2); the WPA3 modes are only
    /// expressed in 0x4301.
    pub security: WifiSecurity,
}

/// What CarPlayStartSession (0x4301) tells the device about the AirPlay endpoint.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StartSessionInfo {
    /// The accessory's addresses on its access point, including the IPv6 link-local one.
    pub ip_addresses: Vec<IpAddr>,
    /// AirPlay port.
    pub port: u16,
    /// AirPlay device identifier, a MAC-format string such as `"AA:BB:CC:DD:EE:FF"`.
    pub device_id: String,
    /// AirPlay pairing public key (the Ed25519 public key); sent as lowercase hex.
    pub public_key: Vec<u8>,
    /// AirPlay source version, e.g. `"280.33.8"`.
    pub source_version: String,
    /// SDK version (0x4301 parameter 6), if any.
    pub sdk_version: Option<String>,
    /// Supports mutual authentication (0x4301 parameter 8), if stated.
    pub supports_mutual_authentication: Option<bool>,
}

/// Everything the accessory says about itself.
///
/// [`AccessoryConfig::new`] fills in defaults; adjust the public fields afterwards.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AccessoryConfig {
    /// 0x1D01 Name (0).
    pub name: String,
    /// 0x1D01 ModelIdentifier (1).
    pub model_identifier: String,
    /// 0x1D01 Manufacturer (2).
    pub manufacturer: String,
    /// 0x1D01 SerialNumber (3).
    pub serial_number: String,
    /// 0x1D01 FirmwareVersion (4).
    pub firmware_version: String,
    /// 0x1D01 HardwareVersion (5).
    pub hardware_version: String,
    /// 0x1D01 CurrentLanguage (12).
    pub current_language: String,
    /// 0x1D01 SupportedLanguage (13), at least one.
    pub supported_languages: Vec<String>,
    /// The Bluetooth adapter's MAC address in display order, for the Bluetooth transport
    /// component (17).
    pub bluetooth_address: [u8; 6],
    /// Name of the wireless CarPlay transport component (24). `None` uses the SSID when
    /// Wi-Fi credentials are known at identification time, else
    /// `"WirelessCarPlayTransport"`; the device accepts any string.
    pub wireless_transport_name: Option<String>,
    /// Optional VehicleInformationComponent (20). Dropped on the retry after a rejection.
    pub vehicle: Option<VehicleInfo>,
    /// Optional ProductPlanUID (34). Omitted unless set: current iOS accepts identification
    /// without it, and sending one may get identification rejected depending on the
    /// product plan's state. Dropped on the retry after a rejection.
    pub product_plan_uid: Option<String>,
    /// Declare CarPlayAvailability (0x4300, received) and CarPlayStartSession (0x4301,
    /// sent), the simplified connection flow. Default on.
    ///
    /// iOS 18 has been reported to reject identification that declares 0x4301 from an
    /// accessory with another certificate type. If the device rejects the message lists
    /// (0x1D01 parameters 6 or 7) the accessory retries once without the pair, and the
    /// Bonjour path still works.
    pub declare_carplay_start_session: bool,
    /// The access point; may also be set later with
    /// [`Accessory::set_wifi_credentials`](crate::accessory::Accessory::set_wifi_credentials).
    /// With [`AccessoryConfig::ask_device_for_wifi`] the accessory sets it itself, and a
    /// value given here is used only if no network qualifies; one set later with
    /// `set_wifi_credentials` is handed over as it is ([`DeviceWifiRequest`]).
    pub wifi: Option<WifiCredentials>,
    /// Shared-network mode only: ask the device for the Wi-Fi network it is on
    /// (RequestWiFiInformation, 0x5700) and hand that network back. `None` (the default)
    /// does not ask. See [`DeviceWifiRequest`].
    pub ask_device_for_wifi: Option<DeviceWifiRequest>,
    /// The AirPlay endpoint; may also be set later with
    /// [`Accessory::set_start_session`](crate::accessory::Accessory::set_start_session).
    pub start_session: Option<StartSessionInfo>,
    /// Metadata to subscribe to after identification and authentication. Default: all.
    pub subscriptions: Subscriptions,
}

impl AccessoryConfig {
    /// A configuration with the given identity and defaults: firmware version from this
    /// crate, hardware version `"1.0"`, language `"en"`, no vehicle information, no
    /// ProductPlanUID, simplified connection flow declared, no Wi-Fi or endpoint yet, every
    /// metadata subscription on.
    pub fn new(
        name: impl Into<String>,
        model_identifier: impl Into<String>,
        manufacturer: impl Into<String>,
        serial_number: impl Into<String>,
        bluetooth_address: [u8; 6],
    ) -> Self {
        Self {
            name: name.into(),
            model_identifier: model_identifier.into(),
            manufacturer: manufacturer.into(),
            serial_number: serial_number.into(),
            firmware_version: env!("CARGO_PKG_VERSION").into(),
            hardware_version: "1.0".into(),
            current_language: "en".into(),
            supported_languages: vec!["en".into()],
            bluetooth_address,
            wireless_transport_name: None,
            vehicle: None,
            product_plan_uid: None,
            declare_carplay_start_session: true,
            wifi: None,
            ask_device_for_wifi: None,
            start_session: None,
            subscriptions: Subscriptions::default(),
        }
    }

    /// Checks every field the accessory will put on the wire.
    pub fn validate(&self) -> Result<(), ConfigError> {
        for (field, value) in [
            ("name", &self.name),
            ("model_identifier", &self.model_identifier),
            ("manufacturer", &self.manufacturer),
            ("serial_number", &self.serial_number),
            ("firmware_version", &self.firmware_version),
            ("hardware_version", &self.hardware_version),
            ("current_language", &self.current_language),
        ] {
            text(field, value)?;
        }
        if self.supported_languages.is_empty() {
            return Err(ConfigError::NoSupportedLanguage);
        }
        for language in &self.supported_languages {
            text("supported_languages", language)?;
        }
        if let Some(name) = &self.wireless_transport_name {
            text("wireless_transport_name", name)?;
        }
        if let Some(vehicle) = &self.vehicle {
            text("vehicle.name", &vehicle.name)?;
            if let Some(display_name) = &vehicle.display_name {
                text("vehicle.display_name", display_name)?;
            }
        }
        if let Some(uid) = &self.product_plan_uid {
            text("product_plan_uid", uid)?;
        }
        if let Some(wifi) = &self.wifi {
            wifi.validate()?;
        }
        if let Some(info) = &self.start_session {
            info.validate()?;
        }
        Ok(())
    }
}

impl fmt::Debug for WifiCredentials {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("WifiCredentials")
            .field("ssid", &self.ssid)
            .field("passphrase", &"<redacted>")
            .field("channel", &self.channel)
            .field("security", &self.security)
            .finish()
    }
}

impl WifiCredentials {
    /// Checks the SSID length and that no string contains NUL.
    pub fn validate(&self) -> Result<(), ConfigError> {
        text("wifi.ssid", &self.ssid)?;
        text("wifi.passphrase", &self.passphrase)?;
        if self.ssid.is_empty() || self.ssid.len() > 32 {
            return Err(ConfigError::SsidLength(self.ssid.len()));
        }
        Ok(())
    }
}

impl StartSessionInfo {
    /// Checks that no string contains NUL and that a public key is present.
    pub fn validate(&self) -> Result<(), ConfigError> {
        text("start_session.device_id", &self.device_id)?;
        text("start_session.source_version", &self.source_version)?;
        if let Some(sdk) = &self.sdk_version {
            text("start_session.sdk_version", sdk)?;
        }
        if self.public_key.is_empty() {
            return Err(ConfigError::EmptyPublicKey);
        }
        Ok(())
    }
}

/// UTF-8 parameters are NUL-terminated on the wire, so a NUL inside would truncate them.
fn text(field: &'static str, value: &str) -> Result<(), ConfigError> {
    if value.contains('\0') {
        Err(ConfigError::InteriorNul(field))
    } else {
        Ok(())
    }
}

/// Invalid accessory configuration.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum ConfigError {
    /// A string would be truncated on the wire.
    #[error("{0} contains a NUL character")]
    InteriorNul(&'static str),
    /// Identification needs at least one supported language.
    #[error("at least one supported language is required")]
    NoSupportedLanguage,
    /// SSIDs are 1 to 32 bytes.
    #[error("SSID must be 1 to 32 bytes, got {0}")]
    SsidLength(usize),
    /// 0x4301 needs the AirPlay public key.
    #[error("the start-session public key is empty")]
    EmptyPublicKey,
    /// The identification message cannot be encoded (too large).
    #[error("identification does not encode: {0}")]
    Identification(#[from] crate::control::MessageError),
}
