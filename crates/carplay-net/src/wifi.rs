//! Wi-Fi interfaces as the kernel (nl80211) reports them: type, radio, the channel an
//! interface is on, and the access point a station is associated with. Used to run the
//! access point next to the host's own Wi-Fi connection (see
//! [`crate::ap::ApConfig::parent`]), and to describe the host's network when the iPhone
//! shares it.

use crate::MacAddr;
use crate::ap::{Band, channel_from_frequency, is_dfs_channel};

/// What an interface is set up as.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InterfaceKind {
    /// A client ("managed") interface.
    Station,
    /// An access point.
    AccessPoint,
    /// Anything else, as the nl80211 interface type number.
    Other(u32),
}

/// Channel width.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ChannelWidth {
    /// 20 MHz without HT (legacy).
    Mhz20NoHt,
    /// 20 MHz.
    Mhz20,
    /// 40 MHz.
    Mhz40,
    /// 80 MHz.
    Mhz80,
    /// 80+80 MHz.
    Mhz80P80,
    /// 160 MHz.
    Mhz160,
    /// 320 MHz.
    Mhz320,
    /// Another width, as the nl80211 number.
    Other(u32),
}

impl ChannelWidth {
    #[cfg_attr(not(target_os = "linux"), allow(dead_code))]
    pub(crate) fn from_nl80211(value: u32) -> Self {
        match value {
            0 => Self::Mhz20NoHt,
            1 => Self::Mhz20,
            2 => Self::Mhz40,
            3 => Self::Mhz80,
            4 => Self::Mhz80P80,
            5 => Self::Mhz160,
            13 => Self::Mhz320,
            other => Self::Other(other),
        }
    }
}

/// The channel an interface is on.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct OperatingChannel {
    /// Primary channel frequency.
    pub freq_mhz: u32,
    /// Width.
    pub width: ChannelWidth,
    /// Center frequency of the whole channel, for widths above 20 MHz.
    pub center_freq1_mhz: Option<u32>,
}

impl OperatingChannel {
    /// Band and primary channel number, for 2.4 GHz channels 1 to 13 and 5 GHz. `None` for
    /// 6 GHz and other frequencies, where the access point cannot run.
    pub fn band_channel(&self) -> Option<(Band, u8)> {
        channel_from_frequency(self.freq_mhz)
    }

    /// Whether an access point may not start here without radar detection.
    pub fn is_dfs(&self) -> bool {
        self.band_channel()
            .is_some_and(|(band, channel)| is_dfs_channel(band, channel))
    }
}

/// One Wi-Fi interface.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WifiInterface {
    /// Interface index.
    pub index: u32,
    /// Interface name.
    pub name: String,
    /// What it is set up as.
    pub kind: InterfaceKind,
    /// Index of the radio (wiphy) it belongs to.
    pub wiphy: u32,
    /// Current MAC address.
    pub mac: Option<MacAddr>,
    /// The channel it is on: for a station, only while connected; for a multi-link (Wi-Fi 7
    /// MLO) one, its first link's.
    pub channel: Option<OperatingChannel>,
    /// For a connected station, the network's SSID.
    pub ssid: Option<Vec<u8>>,
}

impl WifiInterface {
    /// The channel of the network it is connected to, if it is a connected station.
    pub fn station_channel(&self) -> Option<OperatingChannel> {
        (self.kind == InterfaceKind::Station)
            .then_some(self.channel)
            .flatten()
    }
}

/// The access point a station is associated with, as the kernel's scan results describe it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Bss {
    /// The access point's address.
    pub bssid: MacAddr,
    /// Primary channel frequency.
    pub freq_mhz: u32,
    /// The Capability Information field; bit 4 (Privacy) is set on protected networks.
    pub capability: u16,
    /// Information elements, from the last probe response, else the last beacon (SSID,
    /// RSN, vendor elements and the rest, as sent on the air).
    pub ies: Vec<u8>,
}

/// The access point the Wi-Fi station `name` is associated with; `None` when it is not
/// associated (or is not a station). Reads the kernel's scan results only; nothing is
/// scanned or changed.
#[cfg(target_os = "linux")]
pub fn associated_bss(name: &str) -> crate::Result<Option<Bss>> {
    use crate::{Error, iface};
    if !iface::exists(name) {
        return Err(iface::not_found(name));
    }
    if !iface::is_wireless(name) {
        return Err(Error::NotWireless(name.to_owned()));
    }
    let index = iface::index(name)?;
    crate::nl80211::Nl80211::open()
        .and_then(|mut nl| nl.associated_bss(index))
        .map_err(|e| {
            Error::io(
                format!("reading the access point `{name}` is associated with"),
                e,
            )
        })
}

/// Details of the Wi-Fi interface `name`.
#[cfg(target_os = "linux")]
pub fn interface(name: &str) -> crate::Result<WifiInterface> {
    use crate::{Error, iface};
    if !iface::exists(name) {
        return Err(iface::not_found(name));
    }
    if !iface::is_wireless(name) {
        return Err(Error::NotWireless(name.to_owned()));
    }
    let index = iface::index(name)?;
    crate::nl80211::Nl80211::open()
        .and_then(|mut nl| nl.interface(index))
        .map_err(|e| Error::io(format!("reading Wi-Fi details of `{name}`"), e))
}

/// Every Wi-Fi interface.
#[cfg(target_os = "linux")]
pub fn interfaces() -> crate::Result<Vec<WifiInterface>> {
    crate::nl80211::Nl80211::open()
        .and_then(|mut nl| nl.interfaces())
        .map_err(|e| crate::Error::io("listing Wi-Fi interfaces", e))
}

/// The permanent address of the radio behind Wi-Fi interface `name` (what its first
/// interface uses unless something changed it). Stable across restarts and interface
/// changes, so it suits names derived from it. `None` if the kernel does not report it.
#[cfg(target_os = "linux")]
pub fn permanent_address(name: &str) -> Option<MacAddr> {
    crate::iface::validate_name(name).ok()?;
    let path = std::path::Path::new("/sys/class/net")
        .join(name)
        .join("phy80211/macaddress");
    crate::mac::parse(&std::fs::read_to_string(path).ok()?)
}

/// The address for a new virtual interface on a radio. The radio's extra addresses (the
/// ones after its permanent address, which drivers that support several interfaces list)
/// come first; otherwise the permanent address with the locally administered bit toggled,
/// then with further low bits of the first octet changed. Addresses in `in_use` are
/// skipped. The choice depends only on its inputs, so the receiver keeps the same address
/// (and Wi-Fi network identity) across restarts.
pub fn virtual_interface_address(
    permanent: MacAddr,
    radio_addresses: &[MacAddr],
    in_use: &[MacAddr],
) -> MacAddr {
    let free = |mac: &MacAddr| *mac != permanent && !in_use.contains(mac);
    if let Some(mac) = radio_addresses.iter().skip(1).find(|m| free(m)) {
        return *mac;
    }
    (0u8..64)
        .map(|k| {
            let mut mac = permanent;
            mac[0] = (permanent[0] ^ 0x02) ^ (k << 2);
            mac
        })
        .find(free)
        .unwrap_or(permanent)
}

#[cfg(test)]
mod tests {
    use super::*;

    const PERM: MacAddr = [0x9c, 0x12, 0x21, 0xd7, 0x25, 0x80];

    #[test]
    fn picks_a_stable_virtual_address() {
        let listed = [
            PERM,
            [0x9e, 0x12, 0x21, 0xd7, 0x25, 0x80],
            [0x9a, 0x12, 0x21, 0xd7, 0x25, 0x80],
        ];
        assert_eq!(virtual_interface_address(PERM, &listed, &[PERM]), listed[1]);
        assert_eq!(
            virtual_interface_address(PERM, &listed, &[PERM, listed[1]]),
            listed[2]
        );
        // One address only: toggle the locally administered bit.
        assert_eq!(
            virtual_interface_address(PERM, &[PERM], &[PERM]),
            [0x9e, 0x12, 0x21, 0xd7, 0x25, 0x80]
        );
        assert_eq!(
            virtual_interface_address(PERM, &[], &[[0x9e, 0x12, 0x21, 0xd7, 0x25, 0x80]]),
            [0x9a, 0x12, 0x21, 0xd7, 0x25, 0x80]
        );
    }

    #[test]
    fn station_channel_is_band_aware() {
        let mut wifi = WifiInterface {
            index: 3,
            name: "wlan0".into(),
            kind: InterfaceKind::Station,
            wiphy: 0,
            mac: Some(PERM),
            channel: Some(OperatingChannel {
                freq_mhz: 5660,
                width: ChannelWidth::Mhz80,
                center_freq1_mhz: Some(5690),
            }),
            ssid: Some(b"home".to_vec()),
        };
        let channel = wifi.station_channel().unwrap();
        assert_eq!(channel.band_channel(), Some((Band::FiveGhz, 132)));
        assert!(channel.is_dfs());
        wifi.kind = InterfaceKind::AccessPoint;
        assert_eq!(wifi.station_channel(), None);
        let six_ghz = OperatingChannel {
            freq_mhz: 5955,
            width: ChannelWidth::Mhz20,
            center_freq1_mhz: None,
        };
        assert_eq!(six_ghz.band_channel(), None);
        assert!(!six_ghz.is_dfs());
        assert_eq!(ChannelWidth::from_nl80211(13), ChannelWidth::Mhz320);
        assert_eq!(ChannelWidth::from_nl80211(99), ChannelWidth::Other(99));
    }
}
