//! Access point configuration and validation.

use std::fmt;
use std::net::Ipv4Addr;
use std::path::PathBuf;
use std::time::Duration;

use crate::{Error, Result, iface};

/// Wi-Fi band.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Band {
    /// 2.4 GHz (hostapd `hw_mode=g`), channels 1 to 13, 20 MHz.
    TwoPointFourGhz,
    /// 5 GHz (hostapd `hw_mode=a`), up to 80 MHz (802.11ac).
    FiveGhz,
}

impl fmt::Display for Band {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::TwoPointFourGhz => "2.4 GHz",
            Self::FiveGhz => "5 GHz",
        })
    }
}

/// 5 GHz channel numbers hostapd accepts as primary channels here.
const CHANNELS_5GHZ: &[u8] = &[
    36, 40, 44, 48, 52, 56, 60, 64, 100, 104, 108, 112, 116, 120, 124, 128, 132, 136, 140, 144,
    149, 153, 157, 161, 165, 169, 173, 177,
];

/// Largest vendor element list accepted, keeping beacons well under one frame.
const MAX_ELEMENTS_LEN: usize = 1024;

/// The Apple device information element that wireless CarPlay head units put in beacons,
/// probe responses, and association responses: vendor-specific element (221) with Apple's
/// OUI `00:a0:40`. The last byte is `0x21` on 5 GHz and `0x22` on 2.4 GHz. iPhones do not
/// join the head unit's network automatically without it.
pub fn apple_device_ie(band: Band) -> Vec<u8> {
    let last = match band {
        Band::FiveGhz => 0x21,
        Band::TwoPointFourGhz => 0x22,
    };
    vec![0xdd, 0x08, 0x00, 0xa0, 0x40, 0x00, 0x00, 0x02, 0x00, last]
}

/// Whether `channel` on 5 GHz needs radar detection (DFS) before transmitting.
pub fn is_dfs_channel(band: Band, channel: u8) -> bool {
    band == Band::FiveGhz && (52..=144).contains(&channel)
}

/// Center frequency in MHz of a channel (2.4 GHz channels 1 to 13, 5 GHz channels).
pub fn channel_frequency(band: Band, channel: u8) -> u32 {
    match band {
        Band::TwoPointFourGhz => 2407 + 5 * u32::from(channel),
        Band::FiveGhz => 5000 + 5 * u32::from(channel),
    }
}

/// The band and channel number of a frequency in MHz, for the channels an access point
/// here can use: 2.4 GHz channels 1 to 13 and the 5 GHz channels. `None` for anything
/// else, including channel 14 and 6 GHz.
pub fn channel_from_frequency(freq_mhz: u32) -> Option<(Band, u8)> {
    match freq_mhz {
        2412..=2472 if (freq_mhz - 2407).is_multiple_of(5) => u8::try_from((freq_mhz - 2407) / 5)
            .ok()
            .map(|ch| (Band::TwoPointFourGhz, ch)),
        5160..=5885 if freq_mhz.is_multiple_of(5) => u8::try_from((freq_mhz - 5000) / 5)
            .ok()
            .filter(|ch| CHANNELS_5GHZ.contains(ch))
            .map(|ch| (Band::FiveGhz, ch)),
        _ => None,
    }
}

/// The program that runs the access point.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Backend {
    /// hostapd if it is installed, else wpa_supplicant.
    #[default]
    Auto,
    /// hostapd.
    Hostapd,
    /// wpa_supplicant in access point mode. It is installed on nearly every Linux system
    /// with Wi-Fi, since it is also the Wi-Fi client, and distributions build it with AP
    /// support because NetworkManager's hotspot uses it.
    WpaSupplicant,
}

/// SoftAP configuration.
///
/// Security is WPA2-Personal (PSK) with CCMP only; WPA3/SAE and TKIP are not offered, and
/// the SSID is broadcast.
#[derive(Clone, PartialEq, Eq)]
pub struct ApConfig {
    /// Wi-Fi interface to run the AP on, for example `wlan0`. With [`ApConfig::parent`] set,
    /// the name of the virtual interface to create.
    pub interface: String,
    /// Run the AP on a new virtual interface ([`ApConfig::interface`]) on the same radio as
    /// this interface, instead of taking over an interface. The parent keeps its own
    /// connection, so the host stays on its Wi-Fi network. The virtual interface is
    /// deleted on shutdown. Most hardware is on one channel at a time, so the AP must use
    /// the parent's channel while the parent is connected
    /// ([`crate::wifi::interface`] reports it).
    pub parent: Option<String>,
    /// The program that runs the access point.
    pub backend: Backend,
    /// Network name, 1 to 32 bytes of UTF-8.
    pub ssid: String,
    /// WPA2 passphrase, 8 to 63 printable ASCII characters.
    pub passphrase: String,
    /// Band. Use [`ApConfig::with_band`] to change band and channel together.
    pub band: Band,
    /// Primary channel number in `band`.
    pub channel: u8,
    /// ISO 3166-1 alpha-2 country code (uppercase); sets the regulatory domain and, with
    /// hostapd, the country element in beacons (wpa_supplicant sends that element only on
    /// radar channels).
    pub country_code: String,
    /// IPv4 address for the interface (the head unit's address on this network).
    pub address: Ipv4Addr,
    /// Prefix length for `address`.
    pub prefix_len: u8,
    /// Raw information elements (type, length, data...) appended to beacons and probe
    /// responses (hostapd `vendor_elements`). May be empty.
    pub vendor_elements: Vec<u8>,
    /// Raw information elements appended to association responses (hostapd
    /// `assocresp_elements`). May be empty.
    pub assocresp_elements: Vec<u8>,
    /// hostapd binary; `None` searches `PATH`, then `/usr/sbin`, `/sbin`, `/usr/local/sbin`.
    pub hostapd_path: Option<PathBuf>,
    /// wpa_supplicant binary; `None` searches like `hostapd_path`.
    pub wpa_supplicant_path: Option<PathBuf>,
    /// Parent directory for the private (0700) runtime directory holding the hostapd config
    /// and control socket. `None` uses `/run` when writable, else `$XDG_RUNTIME_DIR`, else
    /// the system temp directory.
    pub runtime_dir: Option<PathBuf>,
    /// How long to wait for hostapd to report the AP enabled. DFS channels add the channel
    /// availability check time on top. A start tried again at 20 MHz (see
    /// [`AccessPoint::start`](crate::ap)) waits as long again.
    pub start_timeout: Duration,
}

impl ApConfig {
    /// A 5 GHz configuration on channel 36 (no DFS wait), country `US`, address
    /// 192.168.43.1/24, with the Apple device element in beacons, probe responses, and
    /// association responses.
    pub fn new(
        interface: impl Into<String>,
        ssid: impl Into<String>,
        passphrase: impl Into<String>,
    ) -> Self {
        Self {
            interface: interface.into(),
            parent: None,
            backend: Backend::Auto,
            ssid: ssid.into(),
            passphrase: passphrase.into(),
            band: Band::FiveGhz,
            channel: 36,
            country_code: "US".to_owned(),
            address: Ipv4Addr::new(192, 168, 43, 1),
            prefix_len: 24,
            vendor_elements: apple_device_ie(Band::FiveGhz),
            assocresp_elements: apple_device_ie(Band::FiveGhz),
            hostapd_path: None,
            wpa_supplicant_path: None,
            runtime_dir: None,
            start_timeout: Duration::from_secs(30),
        }
    }

    /// Changes band and channel. Element lists that hold exactly the default Apple device
    /// element for the old band are switched to the new band's element.
    #[must_use]
    pub fn with_band(mut self, band: Band, channel: u8) -> Self {
        let old_default = apple_device_ie(self.band);
        for elements in [&mut self.vendor_elements, &mut self.assocresp_elements] {
            if *elements == old_default {
                *elements = apple_device_ie(band);
            }
        }
        self.band = band;
        self.channel = channel;
        self
    }

    /// Checks every field; errors name the field and the accepted range.
    pub fn validate(&self) -> Result<()> {
        let bad = |msg: String| Err(Error::InvalidConfig(msg));
        iface::validate_name(&self.interface)?;
        if let Some(parent) = &self.parent {
            iface::validate_name(parent)?;
            if *parent == self.interface {
                return bad(format!(
                    "the virtual interface needs a name of its own, not `{parent}`"
                ));
            }
        }
        if self.ssid.is_empty() || self.ssid.len() > 32 {
            return bad(format!(
                "SSID must be 1 to 32 bytes, got {}",
                self.ssid.len()
            ));
        }
        if !(8..=63).contains(&self.passphrase.len())
            || !self.passphrase.bytes().all(|b| (0x20..=0x7e).contains(&b))
        {
            return bad("WPA2 passphrase must be 8 to 63 printable ASCII characters".to_owned());
        }
        match self.band {
            Band::TwoPointFourGhz if !(1..=13).contains(&self.channel) => {
                return bad(format!(
                    "2.4 GHz channel must be 1 to 13, got {}",
                    self.channel
                ));
            }
            Band::FiveGhz if !CHANNELS_5GHZ.contains(&self.channel) => {
                return bad(format!(
                    "{} is not a 5 GHz channel; use 36, 40, 44, 48 or 149 to 161 \
                     (52 to 144 need a radar check before starting)",
                    self.channel
                ));
            }
            _ => {}
        }
        if self.country_code.len() != 2
            || !self.country_code.bytes().all(|b| b.is_ascii_uppercase())
        {
            return bad(format!(
                "country code must be two uppercase letters (ISO 3166-1), got `{}`",
                self.country_code
            ));
        }
        if !(1..=30).contains(&self.prefix_len) {
            return bad(format!(
                "prefix length must be 1 to 30, got {}",
                self.prefix_len
            ));
        }
        let cidr = iface::Ipv4Cidr {
            address: self.address,
            prefix_len: self.prefix_len,
        };
        let host_part = u32::from(self.address) & !cidr.mask();
        if self.address.is_unspecified()
            || self.address.is_loopback()
            || self.address.is_multicast()
            || self.address.is_broadcast()
            || host_part == 0
            || host_part == !cidr.mask()
        {
            return bad(format!(
                "{cidr} is not a usable host address for the AP interface"
            ));
        }
        for (name, elements) in [
            ("vendor_elements", &self.vendor_elements),
            ("assocresp_elements", &self.assocresp_elements),
        ] {
            validate_elements(elements)
                .map_err(|why| Error::InvalidConfig(format!("{name}: {why}")))?;
        }
        if self.start_timeout.is_zero() {
            return bad("start timeout must be positive".to_owned());
        }
        Ok(())
    }

    /// Timeout for hostapd to enable the AP, including the DFS channel availability check
    /// (60 s, or 10 min on the 120 to 128 weather-radar channels) when the channel needs one.
    #[cfg_attr(not(target_os = "linux"), allow(dead_code))]
    pub(crate) fn effective_start_timeout(&self) -> Duration {
        if !is_dfs_channel(self.band, self.channel) {
            self.start_timeout
        } else if (120..=128).contains(&self.channel) {
            self.start_timeout + Duration::from_secs(610)
        } else {
            self.start_timeout + Duration::from_secs(70)
        }
    }
}

impl fmt::Debug for ApConfig {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ApConfig")
            .field("interface", &self.interface)
            .field("parent", &self.parent)
            .field("backend", &self.backend)
            .field("ssid", &self.ssid)
            .field("passphrase", &"<redacted>")
            .field("band", &self.band)
            .field("channel", &self.channel)
            .field("country_code", &self.country_code)
            .field("address", &self.address)
            .field("prefix_len", &self.prefix_len)
            .field("vendor_elements", &HexBytes(&self.vendor_elements))
            .field("assocresp_elements", &HexBytes(&self.assocresp_elements))
            .field("hostapd_path", &self.hostapd_path)
            .field("wpa_supplicant_path", &self.wpa_supplicant_path)
            .field("runtime_dir", &self.runtime_dir)
            .field("start_timeout", &self.start_timeout)
            .finish()
    }
}

struct HexBytes<'a>(&'a [u8]);

impl fmt::Debug for HexBytes<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&hex(self.0))
    }
}

/// Lowercase hex without separators.
pub(crate) fn hex(bytes: &[u8]) -> String {
    use fmt::Write as _;
    let mut out = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        // Writing to a String cannot fail.
        let _ = write!(out, "{b:02x}");
    }
    out
}

/// Checks that `elements` is a sequence of complete `(id, len, data[len])` elements.
fn validate_elements(elements: &[u8]) -> std::result::Result<(), String> {
    if elements.len() > MAX_ELEMENTS_LEN {
        return Err(format!(
            "{} bytes is more than the {MAX_ELEMENTS_LEN}-byte limit",
            elements.len()
        ));
    }
    let mut rest = elements;
    while !rest.is_empty() {
        let [id, len, tail @ ..] = rest else {
            return Err(format!(
                "truncated element header at byte {}",
                elements.len() - rest.len()
            ));
        };
        let len = usize::from(*len);
        if tail.len() < len {
            return Err(format!(
                "element {id} declares {len} bytes but only {} remain",
                tail.len()
            ));
        }
        rest = &tail[len..];
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn valid() -> ApConfig {
        ApConfig::new("wlan0", "CarPlay-Test", "correct horse")
    }

    #[test]
    fn defaults() {
        let cfg = valid();
        cfg.validate().unwrap();
        assert_eq!((cfg.band, cfg.channel), (Band::FiveGhz, 36));
        assert!(!is_dfs_channel(cfg.band, cfg.channel));
        assert_eq!(cfg.country_code, "US");
        assert_eq!(cfg.address, Ipv4Addr::new(192, 168, 43, 1));
        assert_eq!(cfg.prefix_len, 24);
        assert_eq!(
            cfg.vendor_elements,
            [0xdd, 0x08, 0x00, 0xa0, 0x40, 0x00, 0x00, 0x02, 0x00, 0x21]
        );
        assert_eq!(cfg.assocresp_elements, cfg.vendor_elements);
        assert_eq!(cfg.effective_start_timeout(), Duration::from_secs(30));
    }

    #[test]
    fn channels_and_frequencies_convert() {
        assert_eq!(channel_frequency(Band::FiveGhz, 36), 5180);
        assert_eq!(channel_frequency(Band::FiveGhz, 165), 5825);
        assert_eq!(channel_frequency(Band::TwoPointFourGhz, 1), 2412);
        assert_eq!(channel_frequency(Band::TwoPointFourGhz, 13), 2472);
        assert_eq!(channel_from_frequency(5180), Some((Band::FiveGhz, 36)));
        assert_eq!(channel_from_frequency(5660), Some((Band::FiveGhz, 132)));
        assert_eq!(
            channel_from_frequency(2437),
            Some((Band::TwoPointFourGhz, 6))
        );
        // Channel 14, an off-grid 5 GHz frequency, and 6 GHz.
        assert_eq!(channel_from_frequency(2484), None);
        assert_eq!(channel_from_frequency(5185), None);
        assert_eq!(channel_from_frequency(5170), None);
        assert_eq!(channel_from_frequency(5955), None);
        for &ch in CHANNELS_5GHZ {
            assert_eq!(
                channel_from_frequency(channel_frequency(Band::FiveGhz, ch)),
                Some((Band::FiveGhz, ch))
            );
        }
    }

    #[test]
    fn with_band_switches_default_elements_only() {
        let cfg = valid().with_band(Band::TwoPointFourGhz, 6);
        assert_eq!(cfg.vendor_elements.last(), Some(&0x22));
        assert_eq!(cfg.assocresp_elements.last(), Some(&0x22));
        cfg.validate().unwrap();

        let mut custom = valid();
        custom.vendor_elements = vec![0xdd, 0x01, 0x00];
        let cfg = custom.with_band(Band::TwoPointFourGhz, 1);
        assert_eq!(cfg.vendor_elements, vec![0xdd, 0x01, 0x00]);
        assert_eq!(cfg.assocresp_elements.last(), Some(&0x22));
    }

    #[test]
    fn rejects_invalid_fields() {
        type Mutation = Box<dyn Fn(&mut ApConfig)>;
        let cases: Vec<(&str, Mutation)> = vec![
            ("interface", Box::new(|c| c.interface = "bad/name".into())),
            (
                "parent name",
                Box::new(|c| c.parent = Some("bad name".into())),
            ),
            ("parent self", Box::new(|c| c.parent = Some("wlan0".into()))),
            ("ssid empty", Box::new(|c| c.ssid.clear())),
            ("ssid long", Box::new(|c| c.ssid = "x".repeat(33))),
            ("pass short", Box::new(|c| c.passphrase = "1234567".into())),
            ("pass long", Box::new(|c| c.passphrase = "x".repeat(64))),
            (
                "pass newline",
                Box::new(|c| c.passphrase = "abcdefgh\nx".into()),
            ),
            (
                "pass unicode",
                Box::new(|c| c.passphrase = "pässwörter".into()),
            ),
            ("5g channel", Box::new(|c| c.channel = 14)),
            (
                "2g channel",
                Box::new(|c| {
                    c.band = Band::TwoPointFourGhz;
                    c.channel = 14;
                }),
            ),
            ("country", Box::new(|c| c.country_code = "us".into())),
            ("prefix", Box::new(|c| c.prefix_len = 31)),
            (
                "network addr",
                Box::new(|c| c.address = Ipv4Addr::new(192, 168, 43, 0)),
            ),
            (
                "broadcast addr",
                Box::new(|c| c.address = Ipv4Addr::new(192, 168, 43, 255)),
            ),
            ("loopback", Box::new(|c| c.address = Ipv4Addr::LOCALHOST)),
            (
                "truncated ie",
                Box::new(|c| c.vendor_elements = vec![0xdd, 0x05, 1, 2]),
            ),
            (
                "lone ie byte",
                Box::new(|c| c.assocresp_elements = vec![0xdd]),
            ),
            (
                "huge ie",
                Box::new(|c| {
                    c.vendor_elements = [0xdd, 0xff]
                        .into_iter()
                        .chain(std::iter::repeat_n(0, 1100))
                        .collect();
                }),
            ),
            ("timeout", Box::new(|c| c.start_timeout = Duration::ZERO)),
        ];
        for (name, mutate) in cases {
            let mut cfg = valid();
            mutate(&mut cfg);
            assert!(cfg.validate().is_err(), "{name} should be rejected");
        }
    }

    #[test]
    fn accepts_empty_and_multiple_elements() {
        let mut cfg = valid();
        cfg.vendor_elements.clear();
        cfg.assocresp_elements = [apple_device_ie(Band::FiveGhz), vec![0xdd, 0x00]].concat();
        cfg.validate().unwrap();
    }

    #[test]
    fn dfs_extends_start_timeout() {
        let cfg = valid().with_band(Band::FiveGhz, 100);
        assert_eq!(cfg.effective_start_timeout(), Duration::from_secs(100));
        let cfg = valid().with_band(Band::FiveGhz, 124);
        assert_eq!(cfg.effective_start_timeout(), Duration::from_secs(640));
    }

    #[test]
    fn debug_redacts_passphrase() {
        let text = format!("{:?}", valid());
        assert!(!text.contains("correct horse"));
        assert!(text.contains("dd0800a0400000020021"));
    }
}
