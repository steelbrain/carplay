//! Wi-Fi hardware capabilities, parsed from `iw phy <phy> info`.
//!
//! Used for preflight (AP mode support, channel availability) and to advertise only the
//! HT/VHT capabilities the hardware has; hostapd refuses to start if the configuration
//! claims more.

use super::config::Band;

/// Capabilities of one wiphy.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct PhyInfo {
    /// `phy0` etc.
    pub name: String,
    /// "AP" is listed under "Supported interface modes".
    pub supports_ap: bool,
    /// One entry per band section.
    pub bands: Vec<BandInfo>,
    /// "valid interface combinations"; empty when the radio runs one interface at a time.
    pub combinations: Vec<Combination>,
}

/// One allowed combination of interfaces on a radio.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct Combination {
    /// `#{ managed, ... } <= N` groups: interface types and how many of them at most.
    pub limits: Vec<(Vec<String>, u32)>,
    /// Interfaces in total.
    pub total: u32,
    /// Different channels at once.
    pub channels: u32,
}

impl Combination {
    fn allows(&self, kind: &str) -> u32 {
        self.limits
            .iter()
            .filter(|(kinds, _)| kinds.iter().any(|k| k == kind))
            .map(|(_, max)| *max)
            .sum()
    }

    /// Parses `#{ managed } <= 4, #{ AP } <= 1, total <= 4, #channels <= 1, ...`.
    fn parse(text: &str) -> Self {
        let mut combination = Self::default();
        let mut rest = text;
        while let Some(start) = rest.find("#{") {
            let Some((kinds, after)) = rest[start + 2..].split_once('}') else {
                break;
            };
            let max = after
                .trim_start()
                .strip_prefix("<=")
                .and_then(|n| n.split(',').next())
                .and_then(|n| n.trim().parse().ok())
                .unwrap_or(0);
            combination
                .limits
                .push((kinds.split(',').map(|k| k.trim().to_owned()).collect(), max));
            rest = after;
        }
        let number_after = |key: &str| {
            text.find(key)
                .and_then(|i| text[i + key.len()..].split(',').next())
                .and_then(|n| n.trim().parse().ok())
        };
        combination.total = number_after("total <=").unwrap_or(0);
        combination.channels = number_after("#channels <=").unwrap_or(1);
        combination
    }
}

/// One "Band N:" section.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct BandInfo {
    /// HT capability info field ("Capabilities: 0x...").
    pub ht_cap: Option<u16>,
    /// VHT capability info field ("VHT Capabilities (0x...)").
    pub vht_cap: Option<u32>,
    /// Channels listed under "Frequencies:".
    pub channels: Vec<Channel>,
}

/// One channel line.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Channel {
    /// Channel number.
    pub number: u8,
    /// Center frequency, MHz.
    pub freq_mhz: u32,
    /// Not allowed at all in the current regulatory domain.
    pub disabled: bool,
    /// May not initiate radiation (no beaconing) in the current regulatory domain.
    pub no_ir: bool,
    /// Needs radar detection (DFS).
    pub radar: bool,
}

impl Channel {
    fn band(self) -> Option<Band> {
        match self.freq_mhz {
            2400..=2500 => Some(Band::TwoPointFourGhz),
            4900..=5924 => Some(Band::FiveGhz),
            _ => None,
        }
    }
}

impl BandInfo {
    /// The band this section describes, judged by its channel frequencies.
    pub fn band(&self) -> Option<Band> {
        self.channels.first().and_then(|c| c.band())
    }

    /// The channel with this number, if listed.
    pub fn channel(&self, number: u8) -> Option<Channel> {
        self.channels.iter().copied().find(|c| c.number == number)
    }
}

impl PhyInfo {
    /// The section for `band`, if the hardware supports it.
    pub fn band(&self, band: Band) -> Option<&BandInfo> {
        self.bands.iter().find(|b| b.band() == Some(band))
    }

    /// If the radio can run an access point and a station at the same time: how many
    /// different channels it can be on at once while doing so.
    pub fn ap_beside_station(&self) -> Option<u32> {
        self.combinations
            .iter()
            .filter(|c| c.allows("AP") >= 1 && c.allows("managed") >= 1 && c.total >= 2)
            .map(|c| c.channels)
            .max()
    }
}

/// Parses `iw phy <phy> info` output. Unknown lines are ignored.
pub(crate) fn parse_iw_phy_info(text: &str) -> PhyInfo {
    let mut info = PhyInfo::default();
    let mut in_modes = false;
    let mut in_frequencies = false;
    let mut in_combinations = false;
    let mut combinations: Vec<String> = Vec::new();
    for line in text.lines() {
        let depth = line.chars().take_while(|c| *c == '\t').count();
        let trimmed = line.trim();
        if let Some(name) = trimmed.strip_prefix("Wiphy ")
            && depth == 0
        {
            name.trim().clone_into(&mut info.name);
            continue;
        }
        if depth <= 1 {
            in_modes = false;
            in_frequencies = false;
            in_combinations = false;
        }
        if depth == 1 {
            if trimmed == "valid interface combinations:" {
                in_combinations = true;
            } else if trimmed == "Supported interface modes:" {
                in_modes = true;
            } else if trimmed.starts_with("Band ") && trimmed.ends_with(':') {
                info.bands.push(BandInfo::default());
            }
            continue;
        }
        if in_combinations {
            if let Some(entry) = trimmed.strip_prefix("* ") {
                combinations.push(entry.to_owned());
            } else if let Some(entry) = combinations.last_mut() {
                entry.push(' ');
                entry.push_str(trimmed);
            }
            continue;
        }
        if in_modes {
            if trimmed == "* AP" {
                info.supports_ap = true;
            }
            continue;
        }
        let Some(band) = info.bands.last_mut() else {
            continue;
        };
        if depth == 2 {
            in_frequencies = trimmed == "Frequencies:";
            if let Some(hex) = trimmed.strip_prefix("Capabilities: 0x") {
                band.ht_cap = u16::from_str_radix(hex.trim(), 16).ok();
            } else if let Some(rest) = trimmed.strip_prefix("VHT Capabilities (0x") {
                band.vht_cap = rest
                    .split(')')
                    .next()
                    .and_then(|hex| u32::from_str_radix(hex, 16).ok());
            }
            continue;
        }
        if in_frequencies
            && depth == 3
            && let Some(channel) = parse_channel(trimmed)
        {
            band.channels.push(channel);
        }
    }
    info.combinations = combinations.iter().map(|c| Combination::parse(c)).collect();
    info
}

/// Parses `* 5180.0 MHz [36] (23.0 dBm) (radar detection)` and older `* 5180 MHz [36] ...`.
fn parse_channel(line: &str) -> Option<Channel> {
    let rest = line.strip_prefix("* ")?;
    let (freq, rest) = rest.split_once(" MHz [")?;
    let (number, flags) = rest.split_once(']')?;
    let freq_mhz = freq.split('.').next()?.parse().ok()?;
    Some(Channel {
        number: number.parse().ok()?,
        freq_mhz,
        disabled: flags.contains("disabled"),
        no_ir: flags.contains("no IR")
            || flags.contains("no-IR")
            || flags.contains("passive scanning"),
        radar: flags.contains("radar detection"),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    const MT7902: &str = include_str!("../../testdata/iw-phy-mt7902.txt");

    #[test]
    fn parses_mt7902() {
        let info = parse_iw_phy_info(MT7902);
        assert_eq!(info.name, "phy0");
        assert!(info.supports_ap);
        assert_eq!(info.bands.len(), 3);

        let two = info.band(Band::TwoPointFourGhz).unwrap();
        assert_eq!(two.ht_cap, Some(0x97f));
        assert_eq!(two.vht_cap, None);
        assert_eq!(two.channels.len(), 14);
        assert!(two.channel(12).unwrap().disabled);
        assert!(!two.channel(6).unwrap().disabled);

        let five = info.band(Band::FiveGhz).unwrap();
        assert_eq!(five.ht_cap, Some(0x97f));
        assert_eq!(five.vht_cap, Some(0x3390_7132));
        let ch36 = five.channel(36).unwrap();
        assert_eq!(ch36.freq_mhz, 5180);
        assert!(!ch36.disabled && !ch36.no_ir && !ch36.radar);
        assert!(five.channel(52).unwrap().radar);
        assert!(five.channel(169).unwrap().no_ir);
        // The 6 GHz section reuses channel numbers but is not the 5 GHz band.
        assert_eq!(five.channel(1), None);
    }

    #[test]
    fn parses_old_iw_format() {
        let text = "Wiphy phy1\n\tSupported interface modes:\n\t\t * managed\n\t\t * monitor\n\
                    \tBand 1:\n\t\tCapabilities: 0x2fe\n\t\tFrequencies:\n\
                    \t\t\t* 2412 MHz [1] (20.0 dBm)\n\t\t\t* 2484 MHz [14] (disabled)\n\
                    \tsoftware interface modes (can always be added):\n\t\t * AP/VLAN\n";
        let info = parse_iw_phy_info(text);
        assert_eq!(info.name, "phy1");
        assert!(!info.supports_ap, "AP/VLAN under software modes is not AP");
        let band = info.band(Band::TwoPointFourGhz).unwrap();
        assert_eq!(band.ht_cap, Some(0x2fe));
        assert_eq!(band.channel(1).unwrap().freq_mhz, 2412);
        assert!(band.channel(14).unwrap().disabled);
    }

    #[test]
    fn parses_interface_combinations() {
        let info = parse_iw_phy_info(MT7902);
        assert_eq!(
            info.combinations,
            vec![Combination {
                limits: vec![(vec!["managed".into()], 4), (vec!["AP".into()], 1)],
                total: 4,
                channels: 1,
            }]
        );
        assert_eq!(info.ap_beside_station(), Some(1));

        // Intel AX200.
        let ax200 = [
            "Wiphy phy0",
            "\tvalid interface combinations:",
            "\t\t * #{ managed } <= 1, #{ AP, P2P-client, P2P-GO } <= 1, #{ P2P-device } <= 1,",
            "\t\t   total <= 3, #channels <= 2",
            "\tHT Capability overrides:",
        ]
        .join("\n");
        let info = parse_iw_phy_info(&ax200);
        assert_eq!(info.combinations[0].limits.len(), 3);
        assert_eq!(info.ap_beside_station(), Some(2));

        // AP only, or one interface at a time.
        let ap_only = [
            "Wiphy phy0",
            "\tvalid interface combinations:",
            "\t\t * #{ AP } <= 8,",
            "\t\t   total <= 8, #channels <= 1",
        ]
        .join("\n");
        assert_eq!(parse_iw_phy_info(&ap_only).ap_beside_station(), None);
        assert_eq!(parse_iw_phy_info("Wiphy phy0\n").ap_beside_station(), None);
    }

    #[test]
    fn empty_input() {
        assert_eq!(parse_iw_phy_info(""), PhyInfo::default());
    }
}
