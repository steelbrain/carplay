//! Shared-network mode: the iPhone and the receiver are both clients of the user's own
//! network (the receiver on Wi-Fi or Ethernet), and the receiver runs no access point of
//! its own. The decisions here do not depend on the platform, so the Linux receiver and the
//! Android app make them the same way:
//!
//! - the network's security, from its beacon's RSN and WPA elements or from a
//!   NetworkManager `key-mgmt` value ([`NetworkSecurity`]);
//! - which SSID, passphrase and channel to hand the iPhone, from what the host sees and
//!   what the user set, and which networks to refuse ([`SharedNetwork::select`]);
//! - the AccessoryWiFiConfigurationInformation (0x5703) and CarPlayStartSession (0x4301)
//!   values ([`SharedNetwork::wifi_credentials`], [`start_session_addresses`]);
//! - what to say when the iPhone never connects ([`ConnectionWatch`],
//!   [`no_connection_message`]).
//!
//! Inputs are plain values, so any host can fill them: [`HostNetwork`] is what the host
//! sees of the network it is on (from nl80211 and NetworkManager on Linux, from
//! `WifiInfo` on Android), [`SharedSettings`] what the user set. The 0x4301 port and AirPlay
//! identity are the receiver's, as for its own access point.
//!
//! What is known about this mode: real iPhones
//! run CarPlay when 0x5703 names a WPA2-Personal network both devices are on and 0x4301
//! carries the receiver's address on it. Open networks fail (the iPhone joins but never
//! opens the AirPlay connection). The network must let its clients reach each other, and
//! in every report the iPhone was already on it. 0x5703 says security 2 (WPA/WPA2
//! Personal) and carries no BSSID; the channel is the host's live channel, or 0.
//!
//! The device itself can be asked for the network it is on (RequestWiFiInformation,
//! 0x5700); [`SharedNetwork::select_with_device`] chooses with its answer
//! ([`DeviceNetwork`]), and the accessory does the asking when configured to
//! ([`AccessoryConfig::ask_device_for_wifi`](crate::accessory::AccessoryConfig::ask_device_for_wifi)).
//! iOS asks the user before it shares the network.
//!
//! When neither the host nor the user knows the password, a caller can choose to go on
//! without it ([`SharedSettings::allow_unknown_passphrase`]): 0x5703 then carries an empty
//! passphrase. No source covers that case (nor the alternatives: leaving the parameter out,
//! or not answering 0x5702); the empty parameter keeps the message in the shape iOS already
//! sees, and an iPhone already on the network has no use for the password.

use std::fmt;
use std::net::IpAddr;
use std::time::{Duration, Instant};

use crate::accessory::{WifiCredentials, WifiSecurity};
use crate::control::wifi::{WifiInformation, WifiInformationStatus, WifiSecurityType};

/// How long after CarPlayStartSession (0x4301) to wait for the iPhone's AirPlay
/// connection before saying it did not come. iPhones on a shared network connected 5.4 s
/// after StartSession in the one timed report.
pub const NO_CONNECTION_WAIT: Duration = Duration::from_secs(10);

/// What to tell the user when the iPhone was sent to `ssid` and did not connect within
/// [`NO_CONNECTION_WAIT`].
pub fn no_connection_message(ssid: &str) -> String {
    format!(
        "the iPhone did not connect within {} s: it is not on \"{ssid}\", or the network \
         keeps devices apart (client isolation)",
        NO_CONNECTION_WAIT.as_secs()
    )
}

/// Waits for the iPhone's AirPlay connection after CarPlayStartSession (0x4301) on a shared
/// network, and words the problem if it does not come. Sans-IO: call
/// [`ConnectionWatch::start_session_sent`] when the accessory reports
/// [`AccessoryEvent::StartSessionSent`](crate::accessory::AccessoryEvent::StartSessionSent),
/// [`ConnectionWatch::connected`] when the AirPlay connection arrives, and
/// [`ConnectionWatch::handle_timeout`] at [`ConnectionWatch::poll_timeout`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConnectionWatch {
    ssid: String,
    wait: Duration,
    deadline: Option<Instant>,
}

impl ConnectionWatch {
    /// A watch for an iPhone sent to `ssid`, waiting [`NO_CONNECTION_WAIT`].
    pub fn new(ssid: impl Into<String>) -> Self {
        Self {
            ssid: ssid.into(),
            wait: NO_CONNECTION_WAIT,
            deadline: None,
        }
    }

    /// Waits `wait` instead (tests).
    #[must_use]
    pub fn with_wait(mut self, wait: Duration) -> Self {
        self.wait = wait;
        self
    }

    /// The iPhone is sent to `ssid` instead (it named its own network, 0x5701, after the
    /// watch was made).
    pub fn set_ssid(&mut self, ssid: impl Into<String>) {
        self.ssid = ssid.into();
    }

    /// 0x4301 went out: the iPhone should connect within the wait from `now`. A repeat
    /// starts the wait again.
    pub fn start_session_sent(&mut self, now: Instant) {
        self.deadline = Some(now + self.wait);
    }

    /// The iPhone opened the AirPlay connection: nothing to report.
    pub fn connected(&mut self) {
        self.deadline = None;
    }

    /// When to call [`ConnectionWatch::handle_timeout`], if waiting.
    pub fn poll_timeout(&self) -> Option<Instant> {
        self.deadline
    }

    /// The message from [`no_connection_message`], once, if the wait ran out by `now`.
    pub fn handle_timeout(&mut self, now: Instant) -> Option<String> {
        match self.deadline {
            Some(deadline) if now >= deadline => {
                self.deadline = None;
                Some(no_connection_message(&self.ssid))
            }
            _ => None,
        }
    }
}

/// The security of a Wi-Fi network.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum NetworkSecurity {
    /// No encryption.
    Open,
    /// Opportunistic Wireless Encryption ("Enhanced Open"): encrypted, without a password.
    EnhancedOpen,
    /// WEP.
    Wep,
    /// WPA or WPA2 Personal: a pre-shared key (password).
    WpaPersonal,
    /// WPA2/WPA3 Personal transition mode: a pre-shared key and SAE.
    Wpa3Transition,
    /// WPA3 Personal only (SAE).
    Wpa3Only,
    /// WPA, WPA2 or WPA3 Enterprise (802.1X).
    Enterprise,
}

/// Element IDs and suite selectors.
const ELEMENT_RSN: u8 = 48;
const ELEMENT_VENDOR: u8 = 221;
const OUI_IEEE: [u8; 3] = [0x00, 0x0f, 0xac];
const OUI_MICROSOFT: [u8; 3] = [0x00, 0x50, 0xf2];
/// Microsoft vendor element type of the WPA (version 1) element.
const WPA_ELEMENT_TYPE: u8 = 1;
/// The privacy bit of the capability field: encryption without an RSN or WPA element is
/// WEP.
const CAPABILITY_PRIVACY: u16 = 0x0010;

/// What one authentication and key management (AKM) suite list offers.
#[derive(Debug, Default, Clone, Copy)]
#[expect(
    clippy::struct_excessive_bools,
    reason = "one flag per AKM family; any combination can occur"
)]
struct Akms {
    psk: bool,
    sae: bool,
    owe: bool,
    ieee8021x: bool,
}

impl Akms {
    fn add_ieee(&mut self, suite_type: u8) {
        match suite_type {
            // PSK, FT-PSK, PSK-SHA256, FT-PSK-SHA384, PSK-SHA384.
            2 | 4 | 6 | 19 | 20 => self.psk = true,
            // SAE, FT-SAE, SAE-EXT-KEY, FT-SAE-EXT-KEY.
            8 | 9 | 24 | 25 => self.sae = true,
            18 => self.owe = true,
            // 802.1X in its variants (SHA-256, Suite B, FT, FILS).
            1 | 3 | 5 | 11..=17 | 22 | 23 => self.ieee8021x = true,
            _ => {}
        }
    }

    fn security(self) -> Option<NetworkSecurity> {
        match self {
            Self {
                psk: true,
                sae: true,
                ..
            } => Some(NetworkSecurity::Wpa3Transition),
            Self { psk: true, .. } => Some(NetworkSecurity::WpaPersonal),
            Self { sae: true, .. } => Some(NetworkSecurity::Wpa3Only),
            Self { owe: true, .. } => Some(NetworkSecurity::EnhancedOpen),
            Self {
                ieee8021x: true, ..
            } => Some(NetworkSecurity::Enterprise),
            _ => None,
        }
    }
}

/// Reads the AKM suite list of an RSN element body (after the element header). A body that
/// ends before the list means 802.1X, the standard's default.
fn rsn_akms(body: &[u8]) -> Option<Akms> {
    let mut akms = Akms::default();
    if body.get(..2)? != [1, 0] {
        return None;
    }
    // Group cipher (4), pairwise cipher count and list.
    let Some(pairwise_count) = body.get(6..8) else {
        akms.ieee8021x = true;
        return Some(akms);
    };
    let pairwise = usize::from(u16::from_le_bytes([pairwise_count[0], pairwise_count[1]]));
    let akm_at = 8 + 4 * pairwise;
    let Some(akm_count) = body.get(akm_at..akm_at + 2) else {
        akms.ieee8021x = true;
        return Some(akms);
    };
    let count = usize::from(u16::from_le_bytes([akm_count[0], akm_count[1]]));
    let list = body.get(akm_at + 2..akm_at + 2 + 4 * count)?;
    for suite in list.as_chunks::<4>().0 {
        if suite[..3] == OUI_IEEE {
            akms.add_ieee(suite[3]);
        }
    }
    Some(akms)
}

/// Reads the AKM suite list of a WPA (version 1) vendor element body, after the OUI and
/// type.
fn wpa_akms(body: &[u8]) -> Option<Akms> {
    let mut akms = Akms::default();
    if body.get(..2)? != [1, 0] {
        return None;
    }
    let unicast_count = body.get(6..8)?;
    let unicast = usize::from(u16::from_le_bytes([unicast_count[0], unicast_count[1]]));
    let akm_at = 8 + 4 * unicast;
    let akm_count = body.get(akm_at..akm_at + 2)?;
    let count = usize::from(u16::from_le_bytes([akm_count[0], akm_count[1]]));
    let list = body.get(akm_at + 2..akm_at + 2 + 4 * count)?;
    for suite in list.as_chunks::<4>().0 {
        if suite[..3] == OUI_MICROSOFT {
            match suite[3] {
                1 => akms.ieee8021x = true,
                2 => akms.psk = true,
                _ => {}
            }
        }
    }
    Some(akms)
}

impl NetworkSecurity {
    /// The security a beacon or probe response advertises: `elements` are its information
    /// elements, `capability` its capability field. The RSN element decides when present,
    /// else the WPA element; with neither, the privacy bit tells WEP from open. `None`
    /// when an element is malformed or names no AKM suite this knows.
    pub fn from_elements(elements: &[u8], capability: u16) -> Option<Self> {
        let mut rsn = None;
        let mut wpa = None;
        let mut rest = elements;
        while let [id, len, tail @ ..] = rest {
            let len = usize::from(*len);
            let body = tail.get(..len)?;
            match *id {
                ELEMENT_RSN if rsn.is_none() => rsn = Some(rsn_akms(body)?),
                ELEMENT_VENDOR
                    if wpa.is_none()
                        && body.len() >= 4
                        && body[..3] == OUI_MICROSOFT
                        && body[3] == WPA_ELEMENT_TYPE =>
                {
                    wpa = Some(wpa_akms(&body[4..])?);
                }
                _ => {}
            }
            rest = &tail[len..];
        }
        match (rsn, wpa) {
            (Some(rsn), wpa) => {
                // A WPA element next to RSN only adds WPA1-PSK to an otherwise WPA2 network.
                let mut akms = rsn;
                if let Some(wpa) = wpa {
                    akms.psk |= wpa.psk;
                    akms.ieee8021x |= wpa.ieee8021x;
                }
                akms.security()
            }
            (None, Some(wpa)) => wpa.security(),
            (None, None) if capability & CAPABILITY_PRIVACY != 0 => Some(Self::Wep),
            (None, None) => Some(Self::Open),
        }
    }

    /// The security of a NetworkManager Wi-Fi connection, from its
    /// `802-11-wireless-security.key-mgmt` (`None` when the connection has no security
    /// setting, i.e. an open network). `None` for a value this does not know.
    ///
    /// NetworkManager's `wpa-psk` also lets the supplicant use SAE on transition-mode
    /// networks, so it cannot tell WPA2 from WPA2/WPA3; it maps to
    /// [`NetworkSecurity::WpaPersonal`].
    pub fn from_networkmanager(key_mgmt: Option<&str>) -> Option<Self> {
        Some(match key_mgmt {
            None => Self::Open,
            Some("none") => Self::Wep,
            Some("owe") => Self::EnhancedOpen,
            Some("wpa-psk") => Self::WpaPersonal,
            Some("sae") => Self::Wpa3Only,
            Some("ieee8021x" | "wpa-eap" | "wpa-eap-suite-b-192") => Self::Enterprise,
            Some(_) => return None,
        })
    }

    /// The security of an Android device's current Wi-Fi connection, from
    /// `WifiInfo.getCurrentSecurityType()` (API 31+; `-1` when unknown).
    ///
    /// Android reports the type the device connected with, so a WPA2/WPA3 transition
    /// network reads as PSK or SAE depending on the device: SAE maps to `None` (unknown,
    /// allowed) rather than to [`NetworkSecurity::Wpa3Only`], which would refuse a network
    /// that also takes a password. WAPI and DPP are unknown too.
    pub fn from_android(security_type: i32) -> Option<Self> {
        Some(match security_type {
            0 => Self::Open,
            1 => Self::Wep,
            2 => Self::WpaPersonal,
            // EAP, EAP WPA3 Enterprise 192-bit, WAPI certificate, EAP WPA3 Enterprise,
            // OSEN, Passpoint R1/R2 and R3.
            3 | 5 | 8..=12 => Self::Enterprise,
            6 => Self::EnhancedOpen,
            _ => return None,
        })
    }

    /// The security a device states in WiFiInformation (0x5701; only one of the two
    /// layouts carries it), numbered as in 0x5703: 0 open, 1 WEP, 2 WPA/WPA2 Personal.
    /// `None` for other values, which no source describes for 0x5701.
    pub fn from_wifi_information(security: WifiSecurityType) -> Option<Self> {
        match security {
            WifiSecurityType::None => Some(Self::Open),
            WifiSecurityType::Wep => Some(Self::Wep),
            WifiSecurityType::WpaPersonal => Some(Self::WpaPersonal),
            WifiSecurityType::Other(_) => None,
        }
    }

    /// How 0x5703 and 0x4301 describe the network, or `None` if CarPlay cannot use it
    /// here.
    fn for_carplay(self) -> Option<WifiSecurity> {
        match self {
            Self::WpaPersonal => Some(WifiSecurity::Wpa2Personal),
            Self::Wpa3Transition => Some(WifiSecurity::Wpa3Transition),
            Self::Open | Self::EnhancedOpen | Self::Wep | Self::Wpa3Only | Self::Enterprise => None,
        }
    }
}

impl fmt::Display for NetworkSecurity {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Open => "open",
            Self::EnhancedOpen => "Enhanced Open (OWE)",
            Self::Wep => "WEP",
            Self::WpaPersonal => "WPA2 Personal",
            Self::Wpa3Transition => "WPA2/WPA3 Personal",
            Self::Wpa3Only => "WPA3 Personal only",
            Self::Enterprise => "WPA Enterprise (802.1X)",
        })
    }
}

/// What the host knows about the network it is on.
#[derive(Clone, Default, PartialEq, Eq)]
pub struct HostNetwork {
    /// The SSID of the Wi-Fi network the host is connected to; `None` when the host is not
    /// on Wi-Fi (Ethernet) or cannot read it. With `None`, the other fields are taken to
    /// describe the network named in [`SharedSettings::ssid`].
    pub ssid: Option<Vec<u8>>,
    /// The channel the host's Wi-Fi is on, numbered as in 0x5703 (2.4 and 5 GHz); `None`
    /// when not on Wi-Fi or not known.
    pub channel: Option<u8>,
    /// The network's security, when known. Leave it `None` for a 6 GHz connection: 6 GHz
    /// requires WPA3, which says nothing about the same network on 2.4 and 5 GHz.
    pub security: Option<NetworkSecurity>,
    /// The network's passphrase, when the host could read it (from NetworkManager, as
    /// root).
    pub passphrase: Option<String>,
}

impl fmt::Debug for HostNetwork {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("HostNetwork")
            .field("ssid", &self.ssid.as_deref().map(String::from_utf8_lossy))
            .field("channel", &self.channel)
            .field("security", &self.security)
            .field(
                "passphrase",
                &self.passphrase.as_ref().map(|_| "<redacted>"),
            )
            .finish()
    }
}

/// What the user (or the caller) set for the shared network.
#[derive(Clone, Default, PartialEq, Eq)]
pub struct SharedSettings {
    /// The SSID the iPhone uses. Needed when the host is on Ethernet; on Wi-Fi it replaces
    /// the SSID the host is on (for a router whose bands have different names).
    pub ssid: Option<String>,
    /// The network's passphrase, used when the host cannot read it.
    pub passphrase: Option<String>,
    /// When neither the host nor [`SharedSettings::passphrase`] has the password, go on
    /// without it instead of failing with [`SharedNetworkError::NoPassphrase`]: the iPhone
    /// gets the SSID with an empty passphrase in 0x5703 (and 0x4301), and
    /// [`SharedNetwork::passphrase_origin`] is [`Origin::Unknown`]. Off by default. Only
    /// an iPhone already on the network can then use it; how iOS treats the empty
    /// passphrase has no source yet (see the module notes).
    pub allow_unknown_passphrase: bool,
}

impl fmt::Debug for SharedSettings {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SharedSettings")
            .field("ssid", &self.ssid)
            .field(
                "passphrase",
                &self.passphrase.as_ref().map(|_| "<redacted>"),
            )
            .field("allow_unknown_passphrase", &self.allow_unknown_passphrase)
            .finish()
    }
}

/// Where a value of [`SharedNetwork`] came from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Origin {
    /// What the host sees of the network it is on.
    Host,
    /// The user's settings.
    Settings,
    /// Not known: the passphrase is empty, as
    /// [`SharedSettings::allow_unknown_passphrase`] allows (passphrase only).
    Unknown,
    /// The device's own answer, WiFiInformation (0x5701)
    /// ([`SharedNetwork::select_with_device`]).
    Device,
}

/// The device's own Wi-Fi network, as it named it in WiFiInformation (0x5701).
///
/// `Debug` output leaves the passphrase out.
#[derive(Clone, PartialEq, Eq)]
pub struct DeviceNetwork {
    /// SSID.
    pub ssid: String,
    /// Passphrase, if it gave one.
    pub passphrase: Option<String>,
    /// Security, if it said (one of the two 0x5701 layouts carries it).
    pub security: Option<NetworkSecurity>,
}

impl fmt::Debug for DeviceNetwork {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("DeviceNetwork")
            .field("ssid", &self.ssid)
            .field(
                "passphrase",
                &self.passphrase.as_ref().map(|_| "<redacted>"),
            )
            .field("security", &self.security)
            .finish()
    }
}

impl DeviceNetwork {
    /// The network in an answer that succeeded and named one; `None` for a refusal, an
    /// unavailable network or an answer without an SSID.
    pub fn from_wifi_information(answer: &WifiInformation) -> Option<Self> {
        if answer.status != WifiInformationStatus::Success {
            return None;
        }
        Some(Self {
            ssid: answer.ssid.clone()?,
            passphrase: answer.passphrase.clone(),
            security: answer
                .security_type
                .and_then(NetworkSecurity::from_wifi_information),
        })
    }
}

/// The network the iPhone is told to use.
#[derive(Clone, PartialEq, Eq)]
pub struct SharedNetwork {
    /// SSID, 1 to 32 bytes.
    pub ssid: String,
    /// Passphrase: 8 to 63 characters, or 64 hex digits; empty when not known
    /// ([`Origin::Unknown`]).
    pub passphrase: String,
    /// Security as 0x5703 and 0x4301 express it: WPA2 Personal, or WPA2/WPA3 transition.
    pub security: WifiSecurity,
    /// The host's live channel, or 0 when not known (Ethernet, 6 GHz, another SSID).
    pub channel: u8,
    /// Where the SSID came from.
    pub ssid_origin: Origin,
    /// Where the passphrase came from.
    pub passphrase_origin: Origin,
}

impl fmt::Debug for SharedNetwork {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SharedNetwork")
            .field("ssid", &self.ssid)
            .field("passphrase", &"<redacted>")
            .field("security", &self.security)
            .field("channel", &self.channel)
            .field("ssid_origin", &self.ssid_origin)
            .field("passphrase_origin", &self.passphrase_origin)
            .finish()
    }
}

/// Why a shared network cannot be used.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum SharedNetworkError {
    /// The host is not on Wi-Fi and no SSID is set.
    #[error(
        "the host is not on Wi-Fi, so the name (SSID) of the iPhone's Wi-Fi network must be set"
    )]
    NoSsid,
    /// The SSID is not UTF-8 text without NUL characters, which iAP2 cannot carry.
    #[error("the network name {0:?} is not UTF-8 text; set the name as the iPhone shows it")]
    SsidNotText(String),
    /// The SSID is empty or longer than 32 bytes.
    #[error("the network name must be 1 to 32 bytes, got {0}")]
    SsidLength(usize),
    /// The network has no password.
    #[error(
        "\"{0}\" is an open network (no password): iPhones join it but never start CarPlay; \
         give the network a WPA2 password"
    )]
    Open(String),
    /// Enhanced Open (OWE): encrypted, but without a password.
    #[error(
        "\"{0}\" is an Enhanced Open (OWE) network without a password, which CarPlay cannot \
         hand to an iPhone; give the network a WPA2 password"
    )]
    EnhancedOpen(String),
    /// WEP.
    #[error(
        "\"{0}\" uses WEP, which CarPlay does not support; switch the network to WPA2 Personal"
    )]
    Wep(String),
    /// WPA3 Personal only.
    #[error(
        "\"{0}\" accepts only WPA3 (SAE); CarPlay hands the iPhone a WPA2 network here; switch \
         the network to WPA2/WPA3 (transition) or WPA2 Personal"
    )]
    Wpa3Only(String),
    /// 802.1X.
    #[error(
        "\"{0}\" is a WPA Enterprise (802.1X) network; CarPlay can only use a network with a \
         password (WPA2 Personal)"
    )]
    Enterprise(String),
    /// No passphrase from the host or the settings.
    #[error("the password of \"{0}\" is not known")]
    NoPassphrase(String),
    /// The passphrase is not one WPA accepts.
    #[error("the password of \"{ssid}\" cannot be used: {problem}")]
    Passphrase {
        /// The network.
        ssid: String,
        /// What is wrong with it.
        problem: &'static str,
    },
}

/// Why `passphrase` is not a WPA passphrase, or `None` if it is one: 8 to 63 characters
/// (bytes, as WPA counts them) without control characters, or 64 hex digits (the key
/// itself).
pub fn passphrase_problem(passphrase: &str) -> Option<&'static str> {
    if passphrase.len() == 64 {
        return (!passphrase.bytes().all(|b| b.is_ascii_hexdigit()))
            .then_some("64 characters must all be hex digits (a raw key)");
    }
    if !(8..=63).contains(&passphrase.len()) {
        return Some("it must be 8 to 63 characters");
    }
    passphrase
        .chars()
        .any(char::is_control)
        .then_some("it contains a control character")
}

impl SharedNetwork {
    /// Chooses what to hand the iPhone, or says why the network cannot be used.
    ///
    /// - SSID: `settings.ssid` if set, else the host's Wi-Fi network.
    /// - What the host knows about its own network (security, channel, passphrase) applies
    ///   only when the SSID is that network's, or when the host's SSID is not known.
    /// - Security: open, Enhanced Open, WEP, WPA3-only and Enterprise networks are refused;
    ///   an unknown security is taken as WPA2 Personal.
    /// - Passphrase: the host's (the one it actually connects with), else
    ///   `settings.passphrase`, else empty if `settings.allow_unknown_passphrase`. A known
    ///   passphrase must be 8 to 63 characters or 64 hex digits ([`passphrase_problem`]).
    /// - Channel: the host's live channel, else 0.
    pub fn select(
        host: &HostNetwork,
        settings: &SharedSettings,
    ) -> Result<Self, SharedNetworkError> {
        let (ssid, ssid_origin) = match (&settings.ssid, &host.ssid) {
            (Some(ssid), _) => (ssid.clone(), Origin::Settings),
            (None, Some(bytes)) => (
                String::from_utf8(bytes.clone()).map_err(|_| {
                    SharedNetworkError::SsidNotText(String::from_utf8_lossy(bytes).into_owned())
                })?,
                Origin::Host,
            ),
            (None, None) => return Err(SharedNetworkError::NoSsid),
        };
        if ssid.is_empty() || ssid.len() > 32 {
            return Err(SharedNetworkError::SsidLength(ssid.len()));
        }
        // iAP2 strings end at the first NUL: the iPhone would read a shorter name.
        if ssid.contains('\0') {
            return Err(SharedNetworkError::SsidNotText(ssid));
        }
        // What the host knows about its own network says nothing about another one. A host
        // that cannot read its SSID (an Android app without location access) is taken to
        // be on the network named in the settings.
        let host_on_it = host
            .ssid
            .as_deref()
            .is_none_or(|own| own == ssid.as_bytes());
        let security = match host.security.filter(|_| host_on_it) {
            None => WifiSecurity::Wpa2Personal,
            Some(security) => security.for_carplay().ok_or_else(|| {
                let ssid = ssid.clone();
                match security {
                    NetworkSecurity::EnhancedOpen => SharedNetworkError::EnhancedOpen(ssid),
                    NetworkSecurity::Wep => SharedNetworkError::Wep(ssid),
                    NetworkSecurity::Wpa3Only => SharedNetworkError::Wpa3Only(ssid),
                    NetworkSecurity::Enterprise => SharedNetworkError::Enterprise(ssid),
                    _ => SharedNetworkError::Open(ssid),
                }
            })?,
        };
        let (passphrase, passphrase_origin) = match (
            host.passphrase.as_ref().filter(|_| host_on_it),
            &settings.passphrase,
        ) {
            (Some(passphrase), _) => (passphrase.clone(), Origin::Host),
            (None, Some(passphrase)) => (passphrase.clone(), Origin::Settings),
            (None, None) if settings.allow_unknown_passphrase => (String::new(), Origin::Unknown),
            (None, None) => return Err(SharedNetworkError::NoPassphrase(ssid)),
        };
        if passphrase_origin != Origin::Unknown
            && let Some(problem) = passphrase_problem(&passphrase)
        {
            return Err(SharedNetworkError::Passphrase { ssid, problem });
        }
        Ok(Self {
            channel: host.channel.filter(|_| host_on_it).unwrap_or(0),
            ssid,
            passphrase,
            security,
            ssid_origin,
            passphrase_origin,
        })
    }

    /// Like [`SharedNetwork::select`], with the device's own network (its answer to
    /// RequestWiFiInformation, 0x5701) taken as the network the host sees: the device's
    /// SSID, its passphrase, and its security when it gave one. What the host knows of its
    /// own network (channel, security, passphrase) still applies when the host is on the
    /// device's SSID or does not know its own; an SSID in `settings` still wins. Values
    /// taken from the device have [`Origin::Device`].
    pub fn select_with_device(
        host: &HostNetwork,
        settings: &SharedSettings,
        device: &DeviceNetwork,
    ) -> Result<Self, SharedNetworkError> {
        let same = host
            .ssid
            .as_deref()
            .is_none_or(|own| own == device.ssid.as_bytes());
        let seen = HostNetwork {
            ssid: Some(device.ssid.clone().into_bytes()),
            channel: host.channel.filter(|_| same),
            security: host.security.filter(|_| same).or(device.security),
            passphrase: device
                .passphrase
                .clone()
                .or_else(|| host.passphrase.clone().filter(|_| same)),
        };
        let mut network = Self::select(&seen, settings)?;
        if network.ssid_origin == Origin::Host {
            network.ssid_origin = Origin::Device;
        }
        if network.passphrase_origin == Origin::Host
            && device.passphrase.as_deref() == Some(network.passphrase.as_str())
        {
            network.passphrase_origin = Origin::Device;
        }
        Ok(network)
    }

    /// The access point as the iAP2 accessory hands it over in 0x5703 and 0x4301: this
    /// network's SSID and passphrase, its security and channel, and no BSSID.
    pub fn wifi_credentials(&self) -> WifiCredentials {
        WifiCredentials {
            ssid: self.ssid.clone(),
            passphrase: self.passphrase.clone(),
            channel: self.channel,
            security: self.security,
        }
    }
}

/// The receiver's addresses for 0x4301 on a shared network, from the addresses of the
/// interface on it: IPv4 addresses first, then IPv6 link-local ones, in their order, without
/// repeats. Loopback, unspecified, multicast and broadcast addresses and IPv6 addresses of
/// other scopes are left out.
pub fn start_session_addresses(addresses: impl IntoIterator<Item = IpAddr>) -> Vec<IpAddr> {
    let addresses: Vec<IpAddr> = addresses.into_iter().collect();
    let v4 = addresses.iter().filter(|a| match a {
        IpAddr::V4(v4) => {
            !(v4.is_loopback() || v4.is_unspecified() || v4.is_multicast() || v4.is_broadcast())
        }
        IpAddr::V6(_) => false,
    });
    let v6 = addresses
        .iter()
        .filter(|a| matches!(a, IpAddr::V6(v6) if v6.is_unicast_link_local()));
    let mut out = Vec::new();
    for address in v4.chain(v6) {
        if !out.contains(address) {
            out.push(*address);
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use std::net::{Ipv4Addr, Ipv6Addr};

    use super::*;

    /// An RSN element with CCMP and these IEEE AKM suite types.
    fn rsn(akms: &[u8]) -> Vec<u8> {
        let mut body = vec![1, 0, 0x00, 0x0f, 0xac, 4, 1, 0, 0x00, 0x0f, 0xac, 4];
        body.extend_from_slice(&u16::try_from(akms.len()).unwrap().to_le_bytes());
        for akm in akms {
            body.extend_from_slice(&[0x00, 0x0f, 0xac, *akm]);
        }
        body.extend_from_slice(&[0x0c, 0x00]); // RSN capabilities
        let mut element = vec![ELEMENT_RSN, u8::try_from(body.len()).unwrap()];
        element.extend_from_slice(&body);
        element
    }

    /// SSID "Home" and the supported rates, as a beacon starts.
    fn head() -> Vec<u8> {
        let mut out = vec![0, 4];
        out.extend_from_slice(b"Home");
        out.extend_from_slice(&[1, 2, 0x8c, 0x12]);
        out
    }

    fn with(elements: &[&[u8]]) -> Vec<u8> {
        let mut out = head();
        for element in elements {
            out.extend_from_slice(element);
        }
        out
    }

    #[test]
    fn security_from_rsn_and_wpa_elements() {
        let classify = |ies: &[u8]| NetworkSecurity::from_elements(ies, 0x0411);
        assert_eq!(
            classify(&with(&[&rsn(&[2])])),
            Some(NetworkSecurity::WpaPersonal)
        );
        assert_eq!(
            classify(&with(&[&rsn(&[2, 6])])),
            Some(NetworkSecurity::WpaPersonal)
        );
        assert_eq!(
            classify(&with(&[&rsn(&[2, 8])])),
            Some(NetworkSecurity::Wpa3Transition)
        );
        assert_eq!(
            classify(&with(&[&rsn(&[8])])),
            Some(NetworkSecurity::Wpa3Only)
        );
        assert_eq!(
            classify(&with(&[&rsn(&[24, 8])])),
            Some(NetworkSecurity::Wpa3Only)
        );
        assert_eq!(
            classify(&with(&[&rsn(&[1])])),
            Some(NetworkSecurity::Enterprise)
        );
        assert_eq!(
            classify(&with(&[&rsn(&[5, 3])])),
            Some(NetworkSecurity::Enterprise)
        );
        assert_eq!(
            classify(&with(&[&rsn(&[18])])),
            Some(NetworkSecurity::EnhancedOpen)
        );
        // An AKM this does not know.
        assert_eq!(classify(&with(&[&rsn(&[0x7f])])), None);
        // WPA (version 1) PSK only: 00:50:f2 type 1, TKIP, PSK.
        let wpa: &[u8] = &[
            221, 22, 0x00, 0x50, 0xf2, 1, 1, 0, 0x00, 0x50, 0xf2, 2, 1, 0, 0x00, 0x50, 0xf2, 2, 1,
            0, 0x00, 0x50, 0xf2, 2,
        ];
        assert_eq!(classify(&with(&[wpa])), Some(NetworkSecurity::WpaPersonal));
        // WPA1 PSK beside WPA3-only RSN: WPA1 still takes a password.
        assert_eq!(
            classify(&with(&[&rsn(&[8]), wpa])),
            Some(NetworkSecurity::Wpa3Transition)
        );
        // Other vendor elements (WMM: 00:50:f2 type 2) are ignored.
        let wmm: &[u8] = &[221, 7, 0x00, 0x50, 0xf2, 2, 0, 1, 0];
        assert_eq!(
            classify(&with(&[wmm, &rsn(&[2])])),
            Some(NetworkSecurity::WpaPersonal)
        );
    }

    #[test]
    fn security_without_elements_follows_the_privacy_bit() {
        assert_eq!(
            NetworkSecurity::from_elements(&head(), 0x0401),
            Some(NetworkSecurity::Open)
        );
        assert_eq!(
            NetworkSecurity::from_elements(&head(), 0x0411),
            Some(NetworkSecurity::Wep)
        );
        assert_eq!(
            NetworkSecurity::from_elements(&[], 0),
            Some(NetworkSecurity::Open)
        );
    }

    #[test]
    fn malformed_elements_give_no_answer() {
        // Element length past the end.
        assert_eq!(NetworkSecurity::from_elements(&[0, 9, b'x'], 0), None);
        // RSN version 2.
        let mut bad = rsn(&[2]);
        bad[2] = 2;
        assert_eq!(NetworkSecurity::from_elements(&bad, 0), None);
        // AKM count larger than the element.
        let mut short = rsn(&[2]);
        short[14] = 3;
        assert_eq!(NetworkSecurity::from_elements(&short, 0), None);
        // An RSN element that ends after the group cipher means 802.1X.
        let truncated = [ELEMENT_RSN, 6, 1, 0, 0x00, 0x0f, 0xac, 4];
        assert_eq!(
            NetworkSecurity::from_elements(&truncated, 0),
            Some(NetworkSecurity::Enterprise)
        );
    }

    #[test]
    fn security_from_networkmanager() {
        let nm = NetworkSecurity::from_networkmanager;
        assert_eq!(nm(None), Some(NetworkSecurity::Open));
        assert_eq!(nm(Some("none")), Some(NetworkSecurity::Wep));
        assert_eq!(nm(Some("wpa-psk")), Some(NetworkSecurity::WpaPersonal));
        assert_eq!(nm(Some("sae")), Some(NetworkSecurity::Wpa3Only));
        assert_eq!(nm(Some("owe")), Some(NetworkSecurity::EnhancedOpen));
        assert_eq!(nm(Some("wpa-eap")), Some(NetworkSecurity::Enterprise));
        assert_eq!(nm(Some("ieee8021x")), Some(NetworkSecurity::Enterprise));
        assert_eq!(nm(Some("future")), None);
    }

    fn home_wifi() -> HostNetwork {
        HostNetwork {
            ssid: Some(b"Home".to_vec()),
            channel: Some(149),
            security: Some(NetworkSecurity::WpaPersonal),
            passphrase: Some("correct horse".into()),
        }
    }

    #[test]
    fn wifi_host_uses_its_own_network() {
        let net = SharedNetwork::select(&home_wifi(), &SharedSettings::default()).unwrap();
        assert_eq!(
            (net.ssid.as_str(), net.passphrase.as_str(), net.channel),
            ("Home", "correct horse", 149)
        );
        assert_eq!(net.security, WifiSecurity::Wpa2Personal);
        assert_eq!(
            (net.ssid_origin, net.passphrase_origin),
            (Origin::Host, Origin::Host)
        );
        assert_eq!(
            net.wifi_credentials(),
            WifiCredentials {
                ssid: "Home".into(),
                passphrase: "correct horse".into(),
                channel: 149,
                security: WifiSecurity::Wpa2Personal,
            }
        );
        // A transition-mode network keeps saying so (0x4301 security 3).
        let transition = HostNetwork {
            security: Some(NetworkSecurity::Wpa3Transition),
            ..home_wifi()
        };
        let net = SharedNetwork::select(&transition, &SharedSettings::default()).unwrap();
        assert_eq!(net.security, WifiSecurity::Wpa3Transition);
    }

    #[test]
    fn the_hosts_passphrase_wins_and_settings_fill_in() {
        let settings = SharedSettings {
            passphrase: Some("stale password".into()),
            ..SharedSettings::default()
        };
        let net = SharedNetwork::select(&home_wifi(), &settings).unwrap();
        assert_eq!(
            (net.passphrase.as_str(), net.passphrase_origin),
            ("correct horse", Origin::Host)
        );
        let unreadable = HostNetwork {
            passphrase: None,
            ..home_wifi()
        };
        let net = SharedNetwork::select(&unreadable, &settings).unwrap();
        assert_eq!(
            (net.passphrase.as_str(), net.passphrase_origin),
            ("stale password", Origin::Settings)
        );
        assert_eq!(
            SharedNetwork::select(&unreadable, &SharedSettings::default()),
            Err(SharedNetworkError::NoPassphrase("Home".into()))
        );
    }

    #[test]
    fn ethernet_needs_ssid_and_passphrase_from_settings() {
        let ethernet = HostNetwork::default();
        assert_eq!(
            SharedNetwork::select(&ethernet, &SharedSettings::default()),
            Err(SharedNetworkError::NoSsid)
        );
        let ssid_only = SharedSettings {
            ssid: Some("Home".into()),
            ..SharedSettings::default()
        };
        assert_eq!(
            SharedNetwork::select(&ethernet, &ssid_only),
            Err(SharedNetworkError::NoPassphrase("Home".into()))
        );
        let both = SharedSettings {
            passphrase: Some("correct horse".into()),
            ..ssid_only
        };
        let net = SharedNetwork::select(&ethernet, &both).unwrap();
        assert_eq!((net.ssid.as_str(), net.channel), ("Home", 0));
        assert_eq!(net.security, WifiSecurity::Wpa2Personal);
        assert_eq!(
            (net.ssid_origin, net.passphrase_origin),
            (Origin::Settings, Origin::Settings)
        );
    }

    #[test]
    fn an_unknown_passphrase_is_allowed_only_when_asked_for() {
        let unreadable = HostNetwork {
            passphrase: None,
            ..home_wifi()
        };
        let allow = SharedSettings {
            allow_unknown_passphrase: true,
            ..SharedSettings::default()
        };
        let net = SharedNetwork::select(&unreadable, &allow).unwrap();
        assert_eq!((net.ssid.as_str(), net.passphrase.as_str()), ("Home", ""));
        assert_eq!(
            (net.ssid_origin, net.passphrase_origin, net.channel),
            (Origin::Host, Origin::Unknown, 149)
        );
        assert_eq!(net.wifi_credentials().passphrase, "");
        // A known passphrase still wins, and is still checked.
        let net = SharedNetwork::select(&home_wifi(), &allow).unwrap();
        assert_eq!(net.passphrase_origin, Origin::Host);
        let short = HostNetwork {
            passphrase: Some("short".into()),
            ..home_wifi()
        };
        assert!(matches!(
            SharedNetwork::select(&short, &allow),
            Err(SharedNetworkError::Passphrase { .. })
        ));
        let typed = SharedSettings {
            passphrase: Some("1234567".into()),
            ..allow.clone()
        };
        assert!(matches!(
            SharedNetwork::select(&unreadable, &typed),
            Err(SharedNetworkError::Passphrase { .. })
        ));
        // It does not get past the other refusals.
        let open = HostNetwork {
            security: Some(NetworkSecurity::Open),
            ..unreadable.clone()
        };
        assert_eq!(
            SharedNetwork::select(&open, &allow),
            Err(SharedNetworkError::Open("Home".into()))
        );
        assert_eq!(
            SharedNetwork::select(&HostNetwork::default(), &allow),
            Err(SharedNetworkError::NoSsid)
        );
        // On Ethernet with only the SSID set.
        let ethernet = SharedSettings {
            ssid: Some("Home".into()),
            ..allow
        };
        let net = SharedNetwork::select(&HostNetwork::default(), &ethernet).unwrap();
        assert_eq!(
            (net.passphrase.as_str(), net.passphrase_origin, net.channel),
            ("", Origin::Unknown, 0)
        );
    }

    #[test]
    fn another_ssid_does_not_borrow_the_hosts_details() {
        // The host is on "Home" (5 GHz); the iPhone uses "Home-2G", the same router's other
        // band. Neither the host's passphrase nor its channel or security applies.
        let wpa3_host = HostNetwork {
            security: Some(NetworkSecurity::Wpa3Only),
            ..home_wifi()
        };
        let other = SharedSettings {
            ssid: Some("Home-2G".into()),
            passphrase: None,
            ..SharedSettings::default()
        };
        assert_eq!(
            SharedNetwork::select(&wpa3_host, &other),
            Err(SharedNetworkError::NoPassphrase("Home-2G".into()))
        );
        let other = SharedSettings {
            passphrase: Some("other password".into()),
            ..other
        };
        let net = SharedNetwork::select(&wpa3_host, &other).unwrap();
        assert_eq!(
            (net.ssid.as_str(), net.passphrase.as_str(), net.channel),
            ("Home-2G", "other password", 0)
        );
        assert_eq!(net.security, WifiSecurity::Wpa2Personal);
        // Naming the host's own network in the settings is the same as not naming it.
        let same = SharedSettings {
            ssid: Some("Home".into()),
            passphrase: None,
            ..SharedSettings::default()
        };
        let net = SharedNetwork::select(&home_wifi(), &same).unwrap();
        assert_eq!((net.channel, net.passphrase_origin), (149, Origin::Host));
    }

    #[test]
    fn unusable_networks_are_refused() {
        let refuse = |security| {
            SharedNetwork::select(
                &HostNetwork {
                    security: Some(security),
                    ..home_wifi()
                },
                &SharedSettings::default(),
            )
            .unwrap_err()
        };
        let home = || "Home".to_owned();
        assert_eq!(
            refuse(NetworkSecurity::Open),
            SharedNetworkError::Open(home())
        );
        assert_eq!(
            refuse(NetworkSecurity::EnhancedOpen),
            SharedNetworkError::EnhancedOpen(home())
        );
        assert_eq!(
            refuse(NetworkSecurity::Wep),
            SharedNetworkError::Wep(home())
        );
        assert_eq!(
            refuse(NetworkSecurity::Wpa3Only),
            SharedNetworkError::Wpa3Only(home())
        );
        assert_eq!(
            refuse(NetworkSecurity::Enterprise),
            SharedNetworkError::Enterprise(home())
        );
        let message = refuse(NetworkSecurity::Open).to_string();
        assert!(message.contains("open network"), "{message}");
        assert!(message.contains("never start CarPlay"), "{message}");
        // Open is refused even with a passphrase in the settings.
        let settings = SharedSettings {
            ssid: None,
            passphrase: Some("correct horse".into()),
            ..SharedSettings::default()
        };
        let open = HostNetwork {
            security: Some(NetworkSecurity::Open),
            passphrase: None,
            ..home_wifi()
        };
        assert_eq!(
            SharedNetwork::select(&open, &settings),
            Err(SharedNetworkError::Open(home()))
        );
    }

    #[test]
    fn names_and_passphrases_are_checked() {
        let bad_ssid = HostNetwork {
            ssid: Some(vec![b'H', 0xff]),
            ..home_wifi()
        };
        assert!(matches!(
            SharedNetwork::select(&bad_ssid, &SharedSettings::default()),
            Err(SharedNetworkError::SsidNotText(_))
        ));
        // A NUL would end the NUL-terminated iAP2 string early, from any source.
        let nul_host = HostNetwork {
            ssid: Some(b"Ho\0me".to_vec()),
            ..home_wifi()
        };
        assert!(matches!(
            SharedNetwork::select(&nul_host, &SharedSettings::default()),
            Err(SharedNetworkError::SsidNotText(_))
        ));
        let nul_settings = SharedSettings {
            ssid: Some("Ho\0me".into()),
            passphrase: Some("correct horse".into()),
            ..SharedSettings::default()
        };
        assert!(matches!(
            SharedNetwork::select(&HostNetwork::default(), &nul_settings),
            Err(SharedNetworkError::SsidNotText(_))
        ));
        let nul_device = DeviceNetwork {
            ssid: "Ho\0me".into(),
            passphrase: Some("correct horse".into()),
            security: None,
        };
        assert!(matches!(
            SharedNetwork::select_with_device(
                &HostNetwork::default(),
                &SharedSettings::default(),
                &nul_device
            ),
            Err(SharedNetworkError::SsidNotText(_))
        ));
        let long = SharedSettings {
            ssid: Some("x".repeat(33)),
            passphrase: Some("correct horse".into()),
            ..SharedSettings::default()
        };
        assert_eq!(
            SharedNetwork::select(&HostNetwork::default(), &long),
            Err(SharedNetworkError::SsidLength(33))
        );
        assert_eq!(passphrase_problem("12345678"), None);
        assert_eq!(passphrase_problem(&"x".repeat(63)), None);
        assert_eq!(passphrase_problem(&"ab".repeat(32)), None);
        assert!(passphrase_problem("1234567").is_some());
        assert!(passphrase_problem(&"x".repeat(64)).is_some());
        assert!(passphrase_problem("line\nbreak").is_some());
        let short = HostNetwork {
            passphrase: Some("short".into()),
            ..home_wifi()
        };
        assert!(matches!(
            SharedNetwork::select(&short, &SharedSettings::default()),
            Err(SharedNetworkError::Passphrase { .. })
        ));
    }

    #[test]
    fn start_session_addresses_are_ipv4_then_link_local() {
        let link_local = IpAddr::V6(Ipv6Addr::new(
            0xfe80, 0, 0, 0, 0x1c2b, 0x3aff, 0xfe4d, 0x5e6f,
        ));
        let lan = IpAddr::V4(Ipv4Addr::new(192, 168, 1, 219));
        let addresses = start_session_addresses([
            link_local,
            IpAddr::V6(Ipv6Addr::new(0x2001, 0xdb8, 0, 0, 0, 0, 0, 1)),
            IpAddr::V6(Ipv6Addr::LOCALHOST),
            lan,
            IpAddr::V4(Ipv4Addr::LOCALHOST),
            IpAddr::V4(Ipv4Addr::UNSPECIFIED),
            lan,
        ]);
        assert_eq!(addresses, [lan, link_local]);
        assert_eq!(start_session_addresses([]), Vec::<IpAddr>::new());
    }

    #[test]
    fn security_from_android() {
        let android = NetworkSecurity::from_android;
        assert_eq!(android(-1), None);
        assert_eq!(android(0), Some(NetworkSecurity::Open));
        assert_eq!(android(1), Some(NetworkSecurity::Wep));
        assert_eq!(android(2), Some(NetworkSecurity::WpaPersonal));
        assert_eq!(android(3), Some(NetworkSecurity::Enterprise));
        assert_eq!(android(4), None, "SAE: maybe a transition network");
        assert_eq!(android(6), Some(NetworkSecurity::EnhancedOpen));
        assert_eq!(android(9), Some(NetworkSecurity::Enterprise));
        assert_eq!(android(13), None);
    }

    #[test]
    fn a_host_that_cannot_read_its_ssid_describes_the_configured_network() {
        // An Android TV on Wi-Fi without location access: channel and security, no SSID.
        let settings = SharedSettings {
            ssid: Some("Home".into()),
            passphrase: Some("correct horse".into()),
            ..SharedSettings::default()
        };
        let tv = HostNetwork {
            ssid: None,
            channel: Some(36),
            security: NetworkSecurity::from_android(2),
            passphrase: None,
        };
        let net = SharedNetwork::select(&tv, &settings).unwrap();
        assert_eq!((net.ssid.as_str(), net.channel), ("Home", 36));
        assert_eq!(net.passphrase_origin, Origin::Settings);
        let open = HostNetwork {
            security: NetworkSecurity::from_android(0),
            ..tv.clone()
        };
        assert_eq!(
            SharedNetwork::select(&open, &settings),
            Err(SharedNetworkError::Open("Home".into()))
        );
        // Unknown security is allowed and described as WPA2.
        let unknown = HostNetwork {
            security: NetworkSecurity::from_android(-1),
            ..tv
        };
        let net = SharedNetwork::select(&unknown, &settings).unwrap();
        assert_eq!(net.security, WifiSecurity::Wpa2Personal);
    }

    #[test]
    fn connection_watch_reports_once_unless_the_phone_connects() {
        let start = Instant::now();
        let mut watch = ConnectionWatch::new("Home");
        assert_eq!(watch.poll_timeout(), None);
        assert_eq!(watch.handle_timeout(start + Duration::from_secs(60)), None);
        watch.start_session_sent(start);
        assert_eq!(watch.poll_timeout(), Some(start + NO_CONNECTION_WAIT));
        assert_eq!(watch.handle_timeout(start + Duration::from_secs(9)), None);
        assert_eq!(
            watch.handle_timeout(start + NO_CONNECTION_WAIT).as_deref(),
            Some(no_connection_message("Home").as_str())
        );
        assert_eq!(watch.poll_timeout(), None, "once");
        // Connected in time: nothing to say.
        watch.start_session_sent(start);
        watch.connected();
        assert_eq!(watch.poll_timeout(), None);
        assert_eq!(watch.handle_timeout(start + Duration::from_secs(60)), None);
        // Renamed after the iPhone named its own network.
        let mut watch = ConnectionWatch::new("");
        watch.set_ssid("PhoneNet");
        watch.start_session_sent(start);
        assert_eq!(
            watch.handle_timeout(start + NO_CONNECTION_WAIT).as_deref(),
            Some(no_connection_message("PhoneNet").as_str())
        );
        // A second 0x4301 starts the wait again.
        let mut watch = ConnectionWatch::new("Home").with_wait(Duration::from_secs(2));
        watch.start_session_sent(start);
        watch.start_session_sent(start + Duration::from_secs(1));
        assert_eq!(watch.handle_timeout(start + Duration::from_secs(2)), None);
        assert!(
            watch
                .handle_timeout(start + Duration::from_secs(3))
                .is_some()
        );
    }

    fn device(ssid: &str, passphrase: Option<&str>) -> DeviceNetwork {
        DeviceNetwork {
            ssid: ssid.into(),
            passphrase: passphrase.map(str::to_owned),
            security: None,
        }
    }

    #[test]
    fn the_devices_network_fills_in_what_the_host_lacks() {
        // Android TV without the password: the iPhone gives it.
        let unreadable = HostNetwork {
            passphrase: None,
            ..home_wifi()
        };
        let net = SharedNetwork::select_with_device(
            &unreadable,
            &SharedSettings::default(),
            &device("Home", Some("phone password")),
        )
        .unwrap();
        assert_eq!(
            (net.ssid.as_str(), net.passphrase.as_str(), net.channel),
            ("Home", "phone password", 149)
        );
        assert_eq!(
            (net.ssid_origin, net.passphrase_origin),
            (Origin::Device, Origin::Device)
        );
        // Linux on Ethernet: nothing from the host.
        let net = SharedNetwork::select_with_device(
            &HostNetwork::default(),
            &SharedSettings::default(),
            &device("Home", Some("phone password")),
        )
        .unwrap();
        assert_eq!((net.channel, net.ssid_origin), (0, Origin::Device));
        // The device left the passphrase out: the host's applies on the same network.
        let net = SharedNetwork::select_with_device(
            &home_wifi(),
            &SharedSettings::default(),
            &device("Home", None),
        )
        .unwrap();
        assert_eq!(
            (net.passphrase.as_str(), net.passphrase_origin),
            ("correct horse", Origin::Host)
        );
    }

    #[test]
    fn the_device_on_another_network_does_not_borrow_the_hosts_details() {
        let wpa3 = HostNetwork {
            security: Some(NetworkSecurity::Wpa3Only),
            ..home_wifi()
        };
        let net = SharedNetwork::select_with_device(
            &wpa3,
            &SharedSettings::default(),
            &device("Cafe", Some("cafe password")),
        )
        .unwrap();
        assert_eq!(
            (net.ssid.as_str(), net.channel, net.security),
            ("Cafe", 0, WifiSecurity::Wpa2Personal)
        );
        assert_eq!(
            SharedNetwork::select_with_device(
                &home_wifi(),
                &SharedSettings::default(),
                &device("Cafe", None),
            ),
            Err(SharedNetworkError::NoPassphrase("Cafe".into()))
        );
        // The device's own word on security counts when the host knows nothing of it.
        let open = DeviceNetwork {
            security: Some(NetworkSecurity::Open),
            ..device("Cafe", None)
        };
        assert_eq!(
            SharedNetwork::select_with_device(&home_wifi(), &SharedSettings::default(), &open),
            Err(SharedNetworkError::Open("Cafe".into()))
        );
        // A bad passphrase from the device is refused like any other.
        assert!(matches!(
            SharedNetwork::select_with_device(
                &HostNetwork::default(),
                &SharedSettings::default(),
                &device("Home", Some("short")),
            ),
            Err(SharedNetworkError::Passphrase { .. })
        ));
        // An SSID in the settings still wins; the device's passphrase is for its own SSID.
        let settings = SharedSettings {
            ssid: Some("Home-2G".into()),
            passphrase: Some("other password".into()),
            ..SharedSettings::default()
        };
        let net = SharedNetwork::select_with_device(
            &HostNetwork::default(),
            &settings,
            &device("Home", Some("phone password")),
        )
        .unwrap();
        assert_eq!(
            (net.ssid.as_str(), net.passphrase.as_str()),
            ("Home-2G", "other password")
        );
        assert_eq!(
            (net.ssid_origin, net.passphrase_origin),
            (Origin::Settings, Origin::Settings)
        );
    }

    #[test]
    fn device_networks_come_from_successful_answers() {
        use crate::control::wifi::WifiInformationLayout;
        let answer = WifiInformation {
            status: WifiInformationStatus::Success,
            ssid: Some("Home".into()),
            passphrase: Some("phone password".into()),
            security_type: Some(WifiSecurityType::Wep),
            layout: Some(WifiInformationLayout::SecurityFirst),
        };
        let network = DeviceNetwork::from_wifi_information(&answer).unwrap();
        assert_eq!(network.security, Some(NetworkSecurity::Wep));
        assert!(!format!("{network:?}").contains("phone password"));
        let unknown = WifiInformation {
            security_type: Some(WifiSecurityType::Other(9)),
            ..answer.clone()
        };
        assert_eq!(
            DeviceNetwork::from_wifi_information(&unknown)
                .unwrap()
                .security,
            None
        );
        for refusal in [
            WifiInformation::status_only(WifiInformationStatus::UserDeclined),
            WifiInformation::status_only(WifiInformationStatus::Success),
            WifiInformation {
                status: WifiInformationStatus::Unavailable,
                ..answer
            },
        ] {
            assert_eq!(DeviceNetwork::from_wifi_information(&refusal), None);
        }
    }

    #[test]
    fn no_connection_message_names_the_network() {
        assert_eq!(
            no_connection_message("Home"),
            "the iPhone did not connect within 10 s: it is not on \"Home\", or the network \
             keeps devices apart (client isolation)"
        );
    }

    #[test]
    fn debug_output_hides_passphrases() {
        let net = SharedNetwork::select(&home_wifi(), &SharedSettings::default()).unwrap();
        for text in [
            format!("{net:?}"),
            format!("{:?}", home_wifi()),
            format!(
                "{:?}",
                SharedSettings {
                    passphrase: Some("correct horse".into()),
                    ..SharedSettings::default()
                }
            ),
        ] {
            assert!(!text.contains("correct horse"), "{text}");
        }
    }
}
