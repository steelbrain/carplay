//! The network this computer is on, instead of an access point of the receiver's own:
//! `wifi.mode = "auto"`'s fallback when the computer cannot run one, or `wifi.mode =
//! "shared"`. No access point and no DHCP server; the receiver stays a client of the
//! host's network (Wi-Fi or Ethernet) and sends the iPhone there: 0x5703 names that
//! network, 0x4301 carries this interface's addresses.
//!
//! Nothing about the host's network setup changes: addresses, routes, NetworkManager and
//! the interface are only read. The firewall admits the AirPlay port on the interface, then
//! each phone that connects, and is put back on exit. Bonjour stays off unless
//! `wifi.shared.bonjour` is set, since every Apple device on the network would see it.
//!
//! While the receiver runs, it reads the host's network every few seconds ([`Shared::look`])
//! and follows it ([`Shared::follow`]): the iPhone is sent to the interface's addresses and
//! channel as they are, and on another network the receiver starts again.
//!
//! The rules (which networks qualify, what the phone is told) are in
//! [`carplay_iap2::shared_network`], shared with the Android app; this module gathers what
//! the host knows and words the problems in terms of `carplay.toml`.

use std::fmt;
use std::net::IpAddr;
use std::time::{Duration, Instant};

use carplay_iap2::accessory::DeviceWifiRequest;
use carplay_iap2::shared_network::{
    HostNetwork, Origin, SharedNetwork, SharedNetworkError, SharedSettings,
};
use carplay_net::ap::Band;

use crate::config::Config;
use crate::network::Plan;
use crate::state::RememberedNetwork;

/// The host's network, ready for the iPhone.
#[derive(Debug, Clone)]
#[expect(
    clippy::struct_excessive_bools,
    reason = "independent facts: Wi-Fi or not, remembered, Bonjour, following the route"
)]
pub struct Shared {
    /// The host's interface on it.
    pub interface: String,
    /// The interface is Wi-Fi (else Ethernet).
    pub wireless: bool,
    /// What the iPhone is told; `None` while only the iPhone can say (the host knows no
    /// network name, and the iPhone is asked).
    pub network: Option<SharedNetwork>,
    /// Ask the iPhone for its network over Bluetooth first (0x5700): the host cannot
    /// supply the name or the password, and no earlier answer is remembered. iOS asks its
    /// user to allow it, so this is never done when the host knows both.
    pub ask: Option<DeviceWifiRequest>,
    /// The name and password are an earlier answer of an iPhone (state.toml).
    pub remembered: bool,
    /// The receiver's addresses for 0x4301.
    pub addresses: Vec<IpAddr>,
    /// The band the host's Wi-Fi is on, when known.
    pub band: Option<Band>,
    /// Advertise `_airplay._tcp` and look for iPhones with Bonjour.
    pub bonjour: bool,
    /// The name of the network the host's Wi-Fi was on when this was chosen, if it said.
    pub host_ssid: Option<Vec<u8>>,
    /// The host's Wi-Fi channel then, when it has a 2.4 or 5 GHz number.
    pub host_channel: Option<u8>,
    /// The interface is the one the default route took (`wifi.interface` is not set), so
    /// the route says where the host went once it is off this network for good.
    pub follows_route: bool,
    /// Since when the host has been off the network, as [`Shared::follow`] last saw it.
    pub away_since: Option<Instant>,
}

/// How long the host must be off its network, with the default route on another interface,
/// before [`Shared::follow`] takes it to have moved there: a Wi-Fi that reconnects takes
/// a few seconds, and starting again for it would end every Bluetooth link.
const MOVE_GRACE: Duration = Duration::from_secs(20);

/// What the host's interface on the shared network is like now ([`Shared::look`]).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Look {
    /// On Wi-Fi: connected to a network.
    pub connected: bool,
    /// On Wi-Fi: that network's name, if the interface says.
    pub ssid: Option<Vec<u8>>,
    /// On Wi-Fi: its channel, when it has a 2.4 or 5 GHz number.
    pub channel: Option<u8>,
    /// The interface's addresses, as 0x4301 would carry them
    /// ([`start_session_addresses`](carplay_iap2::shared_network::start_session_addresses)).
    pub addresses: Vec<IpAddr>,
    /// The interface the default route is on now, if any; read only when the interface
    /// follows it.
    pub route: Option<String>,
}

/// What [`Shared::follow`] found.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Change {
    /// What the iPhone is sent to still holds.
    Same,
    /// The host is off the network (its Wi-Fi is not connected, or the interface has no
    /// address): what the iPhone is sent to stays, for when it is back.
    Away,
    /// The same network, at other addresses or on another channel: the iPhone is sent there
    /// now ([`Shared::access_point`]).
    Offer,
    /// The host is on another network: start again on it. Why, for the log.
    Moved(String),
}

impl Shared {
    /// Takes in what the host's interface is like now (`look`, read at `now`): the
    /// addresses and the Wi-Fi channel the iPhone is sent to follow it while the host stays
    /// on its network. On Wi-Fi, a network of another name is another network; so is the
    /// default route on another interface (when it is followed) once the host has been off
    /// this one for [`MOVE_GRACE`].
    pub fn follow(&mut self, look: &Look, now: Instant) -> Change {
        if self.wireless
            && look.connected
            && let (Some(was), Some(is)) = (&self.host_ssid, &look.ssid)
            && was != is
        {
            return Change::Moved(format!(
                "{} is on the Wi-Fi network \"{}\" now, not \"{}\"",
                self.interface,
                String::from_utf8_lossy(is),
                String::from_utf8_lossy(was)
            ));
        }
        if (self.wireless && !look.connected) || look.addresses.is_empty() {
            let since = *self.away_since.get_or_insert(now);
            if let Some(route) = look.route.as_ref().filter(|route| {
                self.follows_route
                    && **route != self.interface
                    && now.saturating_duration_since(since) >= MOVE_GRACE
            }) {
                return Change::Moved(format!(
                    "{} has been off its network for {} s, and the default route is on {route} \
                     now",
                    self.interface,
                    MOVE_GRACE.as_secs()
                ));
            }
            return Change::Away;
        }
        self.away_since = None;
        let mut change = Change::Same;
        if look.addresses != self.addresses {
            self.addresses.clone_from(&look.addresses);
            change = Change::Offer;
        }
        if self.wireless && look.channel != self.host_channel {
            self.host_channel = look.channel;
            let channel = look.channel.unwrap_or(0);
            // The channel goes with the host's own network only (`SharedNetwork::select`).
            if let Some(network) = self.network.as_mut().filter(|network| {
                self.host_ssid
                    .as_deref()
                    .is_none_or(|own| own == network.ssid.as_bytes())
            }) && network.channel != channel
            {
                network.channel = channel;
                change = Change::Offer;
            }
            if let Some(ask) = &mut self.ask {
                ask.host.channel = look.channel;
                change = Change::Offer;
            }
        }
        change
    }

    /// Why the host is off the network, while it is ([`Change::Away`]).
    pub fn away_reason(&self) -> Option<String> {
        self.away_since?;
        Some(if self.wireless {
            format!(
                "{} is not connected to Wi-Fi, or has no address on it",
                self.interface
            )
        } else {
            format!("{} has no address", self.interface)
        })
    }
}

/// A shared network that cannot be used, with what to change in `carplay.toml`.
#[derive(Debug)]
pub struct Refused {
    /// Why.
    pub reason: SharedNetworkError,
    /// The interface looked at.
    pub interface: String,
}

impl fmt::Display for Refused {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "shared network on {}: {}", self.interface, self.reason)?;
        let hint = match &self.reason {
            SharedNetworkError::NoSsid => {
                "; set wifi.shared.ssid and wifi.shared.passphrase to the network the iPhone \
                 uses, or turn Bluetooth on so the iPhone is asked"
            }
            SharedNetworkError::SsidNotText(_) | SharedNetworkError::SsidLength(_) => {
                "; set wifi.shared.ssid to the name the iPhone shows"
            }
            SharedNetworkError::NoPassphrase(_) => {
                "; set wifi.shared.passphrase (NetworkManager hands its saved password only to \
                 users it permits, and one kept in a desktop's keyring only within that \
                 desktop's session), or turn Bluetooth on so the iPhone is asked"
            }
            SharedNetworkError::Passphrase { .. } => "; check wifi.shared.passphrase",
            SharedNetworkError::Open(_)
            | SharedNetworkError::EnhancedOpen(_)
            | SharedNetworkError::Wep(_)
            | SharedNetworkError::Wpa3Only(_)
            | SharedNetworkError::Enterprise(_) => {
                "; or set wifi.mode = \"auto\" so the receiver runs its own network"
            }
        };
        f.write_str(hint)
    }
}

// No `source`: the message already contains the reason.
impl std::error::Error for Refused {}

/// Why the network this computer is on cannot be used, for someone who never set
/// `wifi.mode` (`"auto"`'s fallback). The log has the full error.
pub fn plain_reason(err: &anyhow::Error) -> String {
    use SharedNetworkError as E;
    let Some(refused) = err.downcast_ref::<Refused>() else {
        return "this computer is not connected to a network the iPhone can join".to_owned();
    };
    match &refused.reason {
        E::NoSsid => {
            "this computer is connected by cable, not to a Wi-Fi network the iPhone can join"
                .to_owned()
        }
        E::NoPassphrase(ssid) => format!(
            "the receiver cannot read the password of \"{ssid}\", the Wi-Fi network this \
             computer is on"
        ),
        E::Open(ssid) | E::EnhancedOpen(ssid) => format!(
            "\"{ssid}\", the Wi-Fi network this computer is on, has no password, and iPhones \
             do not start CarPlay on such a network"
        ),
        E::Wep(ssid) => format!(
            "\"{ssid}\", the Wi-Fi network this computer is on, uses WEP, which CarPlay does \
             not support"
        ),
        E::Wpa3Only(ssid) => format!(
            "\"{ssid}\", the Wi-Fi network this computer is on, accepts only WPA3, and CarPlay \
             hands the iPhone a WPA2 network"
        ),
        E::Enterprise(ssid) => format!(
            "\"{ssid}\", the Wi-Fi network this computer is on, needs a user name and \
             password (WPA Enterprise), which CarPlay cannot hand to an iPhone"
        ),
        E::SsidNotText(_) | E::SsidLength(_) => {
            "the name of the Wi-Fi network this computer is on cannot be sent to the iPhone"
                .to_owned()
        }
        E::Passphrase { ssid, .. } => {
            format!("the password of \"{ssid}\" is not one an iPhone accepts")
        }
    }
}

/// The settings part of the choice.
fn settings(config: &Config) -> SharedSettings {
    SharedSettings {
        ssid: config.wifi.shared.ssid.clone(),
        passphrase: config.wifi.shared.passphrase.clone(),
        ..SharedSettings::default()
    }
}

/// The network an iPhone named earlier, for a host that lacks the name (`NoSsid`: the most
/// recent one) or the password of its network (`NoPassphrase`: that network's).
fn from_memory(
    host: &HostNetwork,
    settings: &SharedSettings,
    reason: &SharedNetworkError,
    memory: &[RememberedNetwork],
) -> Option<SharedNetwork> {
    let remembered = match reason {
        SharedNetworkError::NoPassphrase(ssid) => memory.iter().find(|n| n.ssid == *ssid)?,
        _ => memory.first()?,
    };
    let ssid = match reason {
        SharedNetworkError::NoSsid => Some(remembered.ssid.clone()),
        _ => settings.ssid.clone(),
    };
    SharedNetwork::select(
        host,
        &SharedSettings {
            ssid,
            passphrase: Some(remembered.passphrase.clone()),
            ..settings.clone()
        },
    )
    .ok()
}

impl Shared {
    /// Decides from what the host sees and the configuration. `wireless`: the interface is
    /// Wi-Fi; `addresses` are its own; `band` the host's Wi-Fi band, if on Wi-Fi. When the
    /// host cannot supply the network's name or password, an earlier answer of an iPhone
    /// (`memory`, most recent first) fills it in, else the iPhone is asked (with Bluetooth
    /// on).
    pub fn choose(
        config: &Config,
        interface: &str,
        wireless: bool,
        host: &HostNetwork,
        band: Option<Band>,
        addresses: impl IntoIterator<Item = IpAddr>,
        memory: &[RememberedNetwork],
    ) -> anyhow::Result<Self> {
        let settings = settings(config);
        let refused = |reason| Refused {
            reason,
            interface: interface.to_owned(),
        };
        let (network, ask, remembered) = match SharedNetwork::select(host, &settings) {
            Ok(network) => (Some(network), None, false),
            Err(reason @ (SharedNetworkError::NoSsid | SharedNetworkError::NoPassphrase(_))) => {
                if let Some(network) = from_memory(host, &settings, &reason, memory) {
                    (Some(network), None, true)
                } else if config.bluetooth.enabled {
                    // What goes out if the iPhone declines: the host's network without a
                    // password, when the host knows its name.
                    let unknown = SharedSettings {
                        allow_unknown_passphrase: true,
                        ..settings.clone()
                    };
                    let provisional = SharedNetwork::select(host, &unknown).ok();
                    let ask = DeviceWifiRequest::new(host.clone(), settings);
                    (provisional, Some(ask), false)
                } else {
                    return Err(refused(reason).into());
                }
            }
            Err(reason) => return Err(refused(reason).into()),
        };
        let addresses = carplay_iap2::shared_network::start_session_addresses(addresses);
        if addresses.is_empty() {
            anyhow::bail!(
                "shared network on {interface}: the interface has no IPv4 or IPv6 link-local \
                 address yet; wait for it to connect, or set wifi.interface"
            );
        }
        Ok(Self {
            interface: interface.to_owned(),
            wireless,
            network,
            ask,
            remembered,
            addresses,
            band,
            bonjour: config.wifi.shared.bonjour,
            host_ssid: host.ssid.clone(),
            host_channel: host.channel,
            follows_route: false,
            away_since: None,
        })
    }

    /// A network plan for the parts of the receiver that expect one: the host's interface,
    /// nothing beside it, the host's channel (0 when not known), no country (no access
    /// point).
    pub fn plan(&self) -> Plan {
        Plan {
            interface: self.interface.clone(),
            parent: None,
            band: self.band.unwrap_or(Band::FiveGhz),
            channel: self.network.as_ref().map_or(0, |n| n.channel),
            channel_reason: "the channel of the network this computer is on".to_owned(),
            country: None,
            summary: self.summary(),
        }
    }

    /// The name of the network the iPhone is sent to, when known before it is asked.
    pub fn ssid(&self) -> Option<&str> {
        self.network.as_ref().map(|n| n.ssid.as_str())
    }

    /// The title of the warning that the receiver uses this network instead of its own.
    pub fn fallback_title(&self) -> String {
        match self.ssid() {
            Some(ssid) => format!("CarPlay uses this computer's network, \"{ssid}\""),
            None => "CarPlay uses this computer's network".to_owned(),
        }
    }

    /// The sentence of that warning that says where the iPhone goes.
    pub fn fallback_sentence(&self) -> String {
        let reach = "and the network has to let its devices reach each other";
        match (self.ssid(), &self.ask) {
            (Some(ssid), None) => format!(
                "So the iPhone is sent to \"{ssid}\": it has to be on that network too, {reach}."
            ),
            (Some(ssid), Some(_)) => format!(
                "So the iPhone is sent to \"{ssid}\" and asked for its password, which iOS asks \
                 its user to allow: it has to be on that network too, {reach}."
            ),
            (None, _) => format!(
                "So the iPhone is asked which Wi-Fi network it is on, which iOS asks its user \
                 to allow: it has to be on the network this computer is on, {reach}."
            ),
        }
    }

    /// One paragraph for the log: what the iPhone is told and what it needs.
    pub fn summary(&self) -> String {
        // Channel 0 is not known, as on 6 GHz (`band_channel` names 2.4 and 5 GHz ones only).
        let medium = match self.network.as_ref().map(|n| n.channel) {
            Some(channel) if self.wireless && channel != 0 => format!("Wi-Fi, channel {channel}"),
            _ if self.wireless => "Wi-Fi".to_owned(),
            _ => "Ethernet".to_owned(),
        };
        let from = |origin| match origin {
            Origin::Settings if self.remembered => "an iPhone's earlier answer",
            Origin::Host if self.wireless => "this computer's connection",
            Origin::Host => "this computer",
            Origin::Settings => "carplay.toml",
            Origin::Unknown => "nowhere: not known, sent empty",
            Origin::Device => "the iPhone's answer",
        };
        let told = match (&self.network, &self.ask) {
            (Some(n), None) => format!(
                "The iPhone is sent to \"{}\" (name from {}, password from {})",
                n.ssid,
                from(n.ssid_origin),
                from(n.passphrase_origin)
            ),
            (Some(n), Some(_)) => format!(
                "The iPhone is sent to \"{}\" (name from {}); it is asked for the password \
                 over Bluetooth, which iOS asks its user to allow",
                n.ssid,
                from(n.ssid_origin)
            ),
            (None, _) => "The iPhone is asked over Bluetooth which Wi-Fi network it is on, \
                          which iOS asks its user to allow,"
                .to_owned(),
        };
        let on = self
            .network
            .as_ref()
            .map_or_else(|| "it".to_owned(), |n| format!("\"{}\"", n.ssid));
        let addresses: Vec<String> = self.addresses.iter().map(ToString::to_string).collect();
        let mut text = format!(
            "shared network: no access point; {} ({medium}) stays as it is. {told} and \
             connects to {}. It must already be on {on}, and the network must let its \
             devices reach each other (no client or guest isolation)",
            self.interface,
            addresses.join(", "),
        );
        if self.band == Some(Band::TwoPointFourGhz) {
            text.push_str(
                ". The network is on 2.4 GHz: Apple recommends 5 GHz, and asks for Bluetooth \
                 to be off during a 2.4 GHz session",
            );
        }
        text.push_str(if self.bonjour {
            ". Bonjour advertises the receiver on the network"
        } else {
            ". No Bonjour on the network (wifi.shared.bonjour)"
        });
        text
    }
}

/// What the host knows about the network on `interface`, read only.
#[cfg(target_os = "linux")]
fn host_network(interface: &str) -> anyhow::Result<(HostNetwork, Option<Band>)> {
    use anyhow::Context as _;
    use carplay_iap2::shared_network::NetworkSecurity;
    use tracing::debug;

    let mut host = HostNetwork::default();
    if !carplay_net::iface::is_wireless(interface) {
        return Ok((host, None));
    }
    let wifi = carplay_net::wifi::interface(interface)
        .with_context(|| format!("reading the Wi-Fi state of {interface}"))?;
    let Some(station) = wifi.station_channel() else {
        anyhow::bail!(
            "shared network on {interface}: it is not connected to a Wi-Fi network; connect \
             the host, or set wifi.interface"
        );
    };
    host.ssid.clone_from(&wifi.ssid);
    let band_channel = station.band_channel();
    host.channel = band_channel.map(|(_, channel)| channel);
    // 6 GHz requires WPA3; what it says is not what the network offers on 2.4 and 5 GHz.
    if band_channel.is_some() {
        match carplay_net::wifi::associated_bss(interface) {
            Ok(Some(bss)) => {
                host.security = NetworkSecurity::from_elements(&bss.ies, bss.capability);
            }
            Ok(None) => debug!(interface, "no scan entry for the access point"),
            Err(err) => debug!(interface, %err, "reading the access point's elements"),
        }
    }
    match carplay_net::networkmanager::active_connection(interface) {
        Ok(Some(nm))
            if nm.kind == carplay_net::networkmanager::WIRELESS
                && (nm.ssid.is_none() || nm.ssid == host.ssid) =>
        {
            if host.security.is_none() && band_channel.is_some() {
                host.security = NetworkSecurity::from_networkmanager(nm.key_mgmt.as_deref());
            }
            if nm.psk.is_none() {
                debug!(
                    interface,
                    connection = nm.id,
                    "NetworkManager gave no password"
                );
            }
            host.passphrase = nm.psk;
        }
        Ok(other) => debug!(
            interface,
            ?other,
            "no NetworkManager Wi-Fi connection to use"
        ),
        Err(err) => debug!(interface, %err, "asking NetworkManager"),
    }
    Ok((host, band_channel.map(|(band, _)| band)))
}

#[cfg(target_os = "linux")]
impl Shared {
    /// Finds the host's network: `wifi.interface`, else the interface carrying the default
    /// route; its addresses; on Wi-Fi the SSID, live channel, security and the password
    /// NetworkManager stores. Then applies the rules, so refused networks stop the
    /// receiver before Bluetooth starts.
    pub fn discover(config: &Config) -> anyhow::Result<Self> {
        use anyhow::{Context as _, bail};
        use carplay_net::iface;

        let interface = match &config.wifi.interface {
            Some(name) => name.clone(),
            None => iface::default_route_interface()
                .context("reading the routing table")?
                .context(
                    "shared network: the host has no default route; connect it to the network, \
                     or set wifi.interface",
                )?,
        };
        if !iface::exists(&interface) {
            bail!("shared network: interface {interface} does not exist");
        }
        if !iface::is_ethernet(&interface) {
            bail!(
                "shared network: {interface} is not an Ethernet or Wi-Fi interface (a VPN or \
                 tunnel?); set wifi.interface to the host's interface on the network the iPhone \
                 is on"
            );
        }
        let (host, band) = host_network(&interface)?;
        let wireless = iface::is_wireless(&interface);
        let mut addresses: Vec<IpAddr> = iface::ipv4_addresses(&interface)
            .with_context(|| format!("reading the addresses of {interface}"))?
            .into_iter()
            .map(|cidr| IpAddr::V4(cidr.address))
            .collect();
        addresses.extend(
            iface::ipv6_link_local_addresses(&interface)
                .unwrap_or_default()
                .into_iter()
                .map(IpAddr::V6),
        );
        let memory = crate::state::remembered_networks(&config.state_dir());
        let mut shared = Self::choose(
            config, &interface, wireless, &host, band, addresses, &memory,
        )?;
        shared.follows_route = config.wifi.interface.is_none();
        Ok(shared)
    }

    /// What the host's interface is like now, for [`Shared::follow`]: on Wi-Fi whether it
    /// is connected, to which network and on which channel; its addresses; the default
    /// route's interface, if the interface follows it. Only reads; a read that fails counts
    /// as not connected, or no address.
    pub fn look(&self) -> Look {
        use carplay_net::iface;
        let mut look = Look::default();
        if self.wireless
            && let Ok(wifi) = carplay_net::wifi::interface(&self.interface)
            && let Some(station) = wifi.station_channel()
        {
            look.connected = true;
            look.ssid = wifi.ssid;
            look.channel = station.band_channel().map(|(_, channel)| channel);
        }
        let ipv4 = iface::ipv4_addresses(&self.interface)
            .unwrap_or_default()
            .into_iter()
            .map(|cidr| IpAddr::V4(cidr.address));
        let ipv6 = iface::ipv6_link_local_addresses(&self.interface)
            .unwrap_or_default()
            .into_iter()
            .map(IpAddr::V6);
        look.addresses = carplay_iap2::shared_network::start_session_addresses(ipv4.chain(ipv6));
        if self.follows_route {
            look.route = iface::default_route_interface().ok().flatten();
        }
        look
    }

    /// The interface's MAC address: the receiver's AirPlay device ID on this network.
    pub fn mac(&self) -> anyhow::Result<[u8; 6]> {
        use anyhow::Context as _;
        carplay_net::iface::mac_address(&self.interface)
            .with_context(|| format!("reading the MAC address of {}", self.interface))
    }

    /// Admits TCP `port` on the interface through the host's firewall, if it has one this
    /// can change; [`FirewallHole::admit`](carplay_net::firewall::FirewallHole::admit) then
    /// admits each phone that connects. A failure is logged: a host without a firewall
    /// needs nothing.
    pub async fn open_firewall(
        &self,
        port: u16,
        record: impl FnMut(Option<&carplay_net::firewall::FirewalldChanges>) + Send + Sync + 'static,
    ) -> Option<carplay_net::firewall::FirewallHole> {
        match carplay_net::firewall::FirewallHole::open_port(&self.interface, port, record).await {
            Ok(hole) => hole,
            Err(err) => {
                tracing::warn!(
                    "could not open TCP port {port} on {} in the firewall ({err}); if the \
                     iPhone cannot connect, allow inbound traffic from it on {}",
                    self.interface,
                    self.interface
                );
                None
            }
        }
    }

    /// The network as the iAP2 accessory hands it to the phone, and whether to ask the
    /// phone for its own first.
    pub fn access_point(&self) -> crate::iap2::AccessPoint {
        crate::iap2::AccessPoint {
            wifi: self.network.as_ref().map(SharedNetwork::wifi_credentials),
            addresses: self.addresses.clone(),
            ask: self.ask.clone(),
        }
    }
}

#[cfg(test)]
mod tests {
    use std::net::{Ipv4Addr, Ipv6Addr};

    use carplay_iap2::accessory::WifiSecurity;
    use carplay_iap2::shared_network::NetworkSecurity;

    use super::*;

    fn config(text: &str) -> Config {
        let config: Config = toml::from_str(text).unwrap();
        config.validate().unwrap();
        config
    }

    fn addresses() -> Vec<IpAddr> {
        vec![
            IpAddr::V6(Ipv6Addr::new(0xfe80, 0, 0, 0, 0, 0, 0, 7)),
            IpAddr::V4(Ipv4Addr::new(192, 168, 1, 219)),
        ]
    }

    fn wifi(security: NetworkSecurity, passphrase: Option<&str>) -> HostNetwork {
        HostNetwork {
            ssid: Some(b"Home".to_vec()),
            channel: Some(149),
            security: Some(security),
            passphrase: passphrase.map(str::to_owned),
        }
    }

    /// No Bluetooth: nothing can ask the iPhone.
    const NO_BLUETOOTH: &str = "[wifi]\nmode = \"shared\"\n[bluetooth]\nenabled = false";

    fn remembered(ssid: &str, passphrase: &str) -> RememberedNetwork {
        RememberedNetwork {
            ssid: ssid.into(),
            passphrase: passphrase.into(),
        }
    }

    #[test]
    fn wifi_host_with_networkmanager_password() {
        let shared = Shared::choose(
            &config("[wifi]\nmode = \"shared\""),
            "wlan0",
            true,
            &wifi(NetworkSecurity::WpaPersonal, Some("correct horse")),
            Some(Band::FiveGhz),
            addresses(),
            &[remembered("Home", "stale password")],
        )
        .unwrap();
        assert_eq!(
            shared.addresses[0],
            IpAddr::V4(Ipv4Addr::new(192, 168, 1, 219))
        );
        let network = shared.network.as_ref().unwrap();
        assert_eq!(network.security, WifiSecurity::Wpa2Personal);
        assert_eq!(
            network.passphrase, "correct horse",
            "the host's, not memory"
        );
        assert!(
            shared.ask.is_none(),
            "the host knows both: the iPhone is not asked"
        );
        assert!(!shared.remembered);
        let plan = shared.plan();
        assert_eq!(
            (plan.interface.as_str(), plan.parent, plan.channel),
            ("wlan0", None, 149)
        );
        let summary = shared.summary();
        for part in [
            "wlan0 (Wi-Fi, channel 149)",
            "sent to \"Home\"",
            "password from this computer's connection",
            "192.168.1.219, fe80::7",
            "client or guest isolation",
            "No Bonjour",
        ] {
            assert!(summary.contains(part), "{part}: {summary}");
        }
        assert!(!summary.contains("correct horse"));
    }

    #[test]
    fn a_wifi_host_on_an_unnumbered_channel_names_none() {
        // 6 GHz: the station's channel has no 2.4 or 5 GHz number.
        let host = HostNetwork {
            channel: None,
            ..wifi(NetworkSecurity::WpaPersonal, Some("correct horse"))
        };
        let shared = Shared::choose(
            &config("[wifi]\nmode = \"shared\""),
            "wlan0",
            true,
            &host,
            None,
            addresses(),
            &[],
        )
        .unwrap();
        assert_eq!(shared.plan().channel, 0);
        let summary = shared.summary();
        assert!(summary.contains("wlan0 (Wi-Fi) stays"), "{summary}");
    }

    #[test]
    fn ethernet_host_takes_both_from_the_file() {
        let file = "[wifi]\nmode = \"shared\"\n[wifi.shared]\nssid = \"Home\"\n\
                    passphrase = \"correct horse\"\nbonjour = true";
        let shared = Shared::choose(
            &config(file),
            "enp2s0",
            false,
            &HostNetwork::default(),
            None,
            addresses(),
            &[],
        )
        .unwrap();
        assert!(!shared.wireless && shared.bonjour);
        assert!(shared.ask.is_none());
        assert_eq!(shared.plan().channel, 0);
        let summary = shared.summary();
        assert!(summary.contains("enp2s0 (Ethernet)"), "{summary}");
        assert!(summary.contains("password from carplay.toml"), "{summary}");
        assert!(summary.contains("Bonjour advertises"), "{summary}");
    }

    #[test]
    fn what_the_host_lacks_the_iphone_is_asked_for() {
        let shared = config("[wifi]\nmode = \"shared\"");
        // Ethernet, nothing set: only the iPhone can name the network.
        let wired = Shared::choose(
            &shared,
            "enp2s0",
            false,
            &HostNetwork::default(),
            None,
            addresses(),
            &[],
        )
        .unwrap();
        assert!(wired.network.is_none() && wired.ask.is_some());
        assert_eq!(wired.ssid(), None);
        assert_eq!(wired.plan().channel, 0);
        let summary = wired.summary();
        assert!(
            summary.contains("asked over Bluetooth which Wi-Fi network it is on"),
            "{summary}"
        );
        assert!(summary.contains("must already be on it,"), "{summary}");
        // Wi-Fi without the password: sent to the host's network, password asked for; if
        // the iPhone declines, the network goes out without one.
        let no_password = Shared::choose(
            &shared,
            "wlan0",
            true,
            &wifi(NetworkSecurity::WpaPersonal, None),
            Some(Band::FiveGhz),
            addresses(),
            &[remembered("Office", "battery staple")],
        )
        .unwrap();
        let ask = no_password.ask.as_ref().expect("asks");
        assert_eq!(ask.host, wifi(NetworkSecurity::WpaPersonal, None));
        let provisional = no_password.network.as_ref().unwrap();
        assert_eq!(
            (provisional.ssid.as_str(), provisional.passphrase.as_str()),
            ("Home", "")
        );
        #[cfg(target_os = "linux")]
        assert_eq!(no_password.access_point().ask, Some(ask.clone()));
        assert!(
            no_password.summary().contains("asked for the password"),
            "{}",
            no_password.summary()
        );
    }

    #[test]
    fn an_earlier_answer_saves_asking_again() {
        let shared = config("[wifi]\nmode = \"shared\"");
        let memory = [
            remembered("Office", "battery staple"),
            remembered("Home", "correct horse"),
        ];
        // The password of the network the host is on.
        let wifi_host = Shared::choose(
            &shared,
            "wlan0",
            true,
            &wifi(NetworkSecurity::WpaPersonal, None),
            Some(Band::FiveGhz),
            addresses(),
            &memory,
        )
        .unwrap();
        let network = wifi_host.network.as_ref().unwrap();
        assert_eq!(
            (network.ssid.as_str(), network.passphrase.as_str()),
            ("Home", "correct horse")
        );
        assert!(wifi_host.ask.is_none() && wifi_host.remembered);
        assert!(
            wifi_host
                .summary()
                .contains("password from an iPhone's earlier answer"),
            "{}",
            wifi_host.summary()
        );
        // On Ethernet, the most recent one.
        let wired = Shared::choose(
            &shared,
            "enp2s0",
            false,
            &HostNetwork::default(),
            None,
            addresses(),
            &memory,
        )
        .unwrap();
        assert_eq!(wired.ssid(), Some("Office"));
        assert!(wired.ask.is_none() && wired.remembered);
    }

    #[test]
    fn problems_name_the_setting_to_change() {
        let shared = config(NO_BLUETOOTH);
        let refuse = |host: &HostNetwork| {
            Shared::choose(&shared, "eth0", false, host, None, addresses(), &[])
                .unwrap_err()
                .to_string()
        };
        let no_ssid = refuse(&HostNetwork::default());
        assert!(no_ssid.starts_with("shared network on eth0: the host is not on Wi-Fi"));
        assert!(no_ssid.contains("set wifi.shared.ssid and wifi.shared.passphrase"));
        assert!(no_ssid.contains("turn Bluetooth on"));
        let no_password = refuse(&wifi(NetworkSecurity::WpaPersonal, None));
        assert!(no_password.contains("password of \"Home\" is not known"));
        assert!(no_password.contains("set wifi.shared.passphrase"));
        let open = refuse(&wifi(NetworkSecurity::Open, None));
        assert!(open.contains("open network"), "{open}");
        assert!(open.contains("wifi.mode = \"auto\""), "{open}");
        for security in [
            NetworkSecurity::Enterprise,
            NetworkSecurity::Wpa3Only,
            NetworkSecurity::Wep,
        ] {
            let text = refuse(&wifi(security, Some("correct horse")));
            assert!(text.contains("wifi.mode = \"auto\""), "{text}");
        }
        // The refusal stays reachable for callers that sort problems.
        let err = Shared::choose(
            &shared,
            "eth0",
            false,
            &HostNetwork::default(),
            None,
            addresses(),
            &[],
        )
        .unwrap_err();
        assert!(matches!(
            err.downcast_ref::<Refused>().map(|r| &r.reason),
            Some(SharedNetworkError::NoSsid)
        ));
        let no_address = Shared::choose(
            &config("[wifi]\nmode = \"shared\"\n[wifi.shared]\nssid = \"Home\"\npassphrase = \"correct horse\""),
            "eth0",
            false,
            &HostNetwork::default(),
            None,
            [IpAddr::V4(Ipv4Addr::LOCALHOST)],
            &[],
        )
        .unwrap_err()
        .to_string();
        assert!(
            no_address.contains("no IPv4 or IPv6 link-local address"),
            "{no_address}"
        );
    }

    #[test]
    fn plain_reasons_avoid_settings() {
        let shared = config("[bluetooth]\nenabled = false");
        let reason = |host: &HostNetwork| {
            plain_reason(
                &Shared::choose(&shared, "wlan0", true, host, None, addresses(), &[]).unwrap_err(),
            )
        };
        assert_eq!(
            reason(&HostNetwork::default()),
            "this computer is connected by cable, not to a Wi-Fi network the iPhone can join"
        );
        let no_password = reason(&wifi(NetworkSecurity::WpaPersonal, None));
        assert!(
            no_password.contains("cannot read the password of \"Home\""),
            "{no_password}"
        );
        let open = reason(&wifi(NetworkSecurity::Open, None));
        assert!(open.contains("has no password"), "{open}");
        for text in [no_password, open] {
            assert!(!text.contains("wifi."), "{text}");
        }
        assert_eq!(
            plain_reason(&anyhow::anyhow!("no default route")),
            "this computer is not connected to a network the iPhone can join"
        );
    }

    #[test]
    fn two_point_four_ghz_is_flagged() {
        let shared = Shared::choose(
            &config("[wifi]\nmode = \"shared\""),
            "wlan0",
            true,
            &HostNetwork {
                channel: Some(6),
                ..wifi(NetworkSecurity::Wpa3Transition, Some("correct horse"))
            },
            Some(Band::TwoPointFourGhz),
            addresses(),
            &[],
        )
        .unwrap();
        assert_eq!(
            shared.network.as_ref().map(|n| n.security),
            Some(WifiSecurity::Wpa3Transition)
        );
        assert!(shared.summary().contains("2.4 GHz"));
    }

    /// The host on "Home", channel 149, at 192.168.1.219 and fe80::7, its interface found by
    /// the default route.
    fn following() -> Shared {
        let mut shared = Shared::choose(
            &config("[wifi]\nmode = \"shared\""),
            "wlan0",
            true,
            &wifi(NetworkSecurity::WpaPersonal, Some("correct horse")),
            Some(Band::FiveGhz),
            addresses(),
            &[],
        )
        .unwrap();
        shared.follows_route = true;
        shared
    }

    /// `following`'s host as it is at the start.
    fn on_home() -> Look {
        Look {
            connected: true,
            ssid: Some(b"Home".to_vec()),
            channel: Some(149),
            addresses: following().addresses,
            route: Some("wlan0".to_owned()),
        }
    }

    #[test]
    fn a_new_address_on_the_same_network_is_where_the_iphone_is_sent() {
        let mut shared = following();
        let start = Instant::now();
        assert_eq!(shared.follow(&on_home(), start), Change::Same);
        // DHCP gave the host another address.
        let renewed = Look {
            addresses: vec![
                IpAddr::V4(Ipv4Addr::new(192, 168, 1, 40)),
                IpAddr::V6(Ipv6Addr::new(0xfe80, 0, 0, 0, 0, 0, 0, 7)),
            ],
            ..on_home()
        };
        assert_eq!(shared.follow(&renewed, start), Change::Offer);
        assert_eq!(shared.addresses, renewed.addresses);
        #[cfg(target_os = "linux")]
        assert_eq!(shared.access_point().addresses, renewed.addresses);
        assert_eq!(shared.follow(&renewed, start), Change::Same);
        // Roamed to another access point of the network, on channel 36.
        let roamed = Look {
            channel: Some(36),
            ..renewed.clone()
        };
        assert_eq!(shared.follow(&roamed, start), Change::Offer);
        assert_eq!(shared.network.as_ref().map(|n| n.channel), Some(36));
        assert_eq!(shared.plan().channel, 36);
    }

    #[test]
    fn a_host_off_its_network_keeps_what_the_iphone_is_sent_until_it_is_back() {
        let mut shared = following();
        let start = Instant::now();
        let sent = shared.addresses.clone();
        let disconnected = Look {
            connected: false,
            ssid: None,
            channel: None,
            addresses: Vec::new(),
            route: None,
        };
        for after in [0, 30, 300] {
            assert_eq!(
                shared.follow(&disconnected, start + Duration::from_secs(after)),
                Change::Away
            );
        }
        assert_eq!(shared.addresses, sent);
        assert!(
            shared
                .away_reason()
                .unwrap()
                .contains("wlan0 is not connected"),
            "{:?}",
            shared.away_reason()
        );
        // Connected again, before its address came back: still off the network.
        let no_address = Look {
            addresses: Vec::new(),
            ..on_home()
        };
        assert_eq!(shared.follow(&no_address, start), Change::Away);
        assert_eq!(shared.follow(&on_home(), start), Change::Same);
        assert_eq!(shared.away_reason(), None);
    }

    #[test]
    fn another_network_is_a_move() {
        let mut shared = following();
        let start = Instant::now();
        // Another Wi-Fi network: at once.
        let office = Look {
            ssid: Some(b"Office".to_vec()),
            ..on_home()
        };
        match shared.follow(&office, start) {
            Change::Moved(why) => {
                assert!(why.contains("\"Office\" now, not \"Home\""), "{why}");
            }
            other => panic!("{other:?}"),
        }
        // The default route on another interface counts once the host has been off its
        // network a while: a Wi-Fi that reconnects comes back within it.
        let mut shared = following();
        let cable = Look {
            connected: false,
            ssid: None,
            channel: None,
            addresses: Vec::new(),
            route: Some("enp2s0".to_owned()),
        };
        assert_eq!(shared.follow(&cable, start), Change::Away);
        assert_eq!(
            shared.follow(&cable, start + Duration::from_secs(10)),
            Change::Away
        );
        match shared.follow(&cable, start + MOVE_GRACE) {
            Change::Moved(why) => assert!(why.contains("default route is on enp2s0"), "{why}"),
            other => panic!("{other:?}"),
        }
        // While the host stays on its network, a route that moved (a cable plugged in)
        // leaves the iPhone where it is.
        let mut shared = following();
        let plugged = Look {
            route: Some("enp2s0".to_owned()),
            ..on_home()
        };
        assert_eq!(
            shared.follow(&plugged, start + Duration::from_secs(600)),
            Change::Same
        );
        // With `wifi.interface` set, the route is not followed.
        let mut shared = following();
        shared.follows_route = false;
        assert_eq!(shared.follow(&cable, start), Change::Away);
        assert_eq!(
            shared.follow(&cable, start + Duration::from_secs(600)),
            Change::Away
        );
    }

    #[test]
    fn the_channel_goes_with_the_hosts_own_network_only() {
        // The iPhone is sent to a network named in carplay.toml, not the host's: its channel
        // is not known, and stays 0 when the host's changes.
        let file = "[wifi]\nmode = \"shared\"\n[wifi.shared]\nssid = \"Car\"\n\
                    passphrase = \"battery staple\"";
        let mut shared = Shared::choose(
            &config(file),
            "wlan0",
            true,
            &wifi(NetworkSecurity::WpaPersonal, Some("correct horse")),
            Some(Band::FiveGhz),
            addresses(),
            &[],
        )
        .unwrap();
        assert_eq!(shared.plan().channel, 0);
        let roamed = Look {
            channel: Some(36),
            ..on_home()
        };
        assert_eq!(shared.follow(&roamed, Instant::now()), Change::Same);
        assert_eq!(shared.plan().channel, 0);
        assert_eq!(shared.host_channel, Some(36));
        // Asking the iPhone: its answer takes the host's channel when it names the host's
        // network, so the request has the new one.
        let mut asking = Shared::choose(
            &config("[wifi]\nmode = \"shared\""),
            "wlan0",
            true,
            &wifi(NetworkSecurity::WpaPersonal, None),
            Some(Band::FiveGhz),
            addresses(),
            &[],
        )
        .unwrap();
        assert_eq!(asking.follow(&roamed, Instant::now()), Change::Offer);
        assert_eq!(asking.ask.as_ref().unwrap().host.channel, Some(36));
        assert_eq!(asking.network.as_ref().map(|n| n.channel), Some(36));
    }

    #[test]
    fn an_ethernet_host_is_off_its_network_without_an_address() {
        let mut shared = Shared::choose(
            &config("[wifi]\nmode = \"shared\"\n[wifi.shared]\nssid = \"Home\"\npassphrase = \"correct horse\""),
            "enp2s0",
            false,
            &HostNetwork::default(),
            None,
            addresses(),
            &[],
        )
        .unwrap();
        let wired = Look {
            addresses: shared.addresses.clone(),
            ..Look::default()
        };
        // Not on Wi-Fi: "not connected" says nothing.
        assert_eq!(shared.follow(&wired, Instant::now()), Change::Same);
        assert_eq!(
            shared.follow(&Look::default(), Instant::now()),
            Change::Away
        );
        assert_eq!(
            shared.away_reason().as_deref(),
            Some("enp2s0 has no address")
        );
    }
}
