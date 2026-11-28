//! Renders the hostapd configuration file.
//!
//! Tuned for iPhone clients: WPA2-PSK with CCMP only, WMM on (required for 802.11n/ac
//! rates), 802.11n on both bands, and 802.11ac at 80 MHz on 5 GHz when the hardware and the
//! regulatory domain allow it. HT/VHT capability flags are derived from what the hardware
//! reports, because hostapd rejects flags the driver lacks. A driver that still refuses the
//! wide channel gets one more try at 20 MHz with no HT40, VHT or capability options
//! ([`Width::Twenty`]).

use std::fmt::Write as _;
use std::path::Path;

use super::config::{ApConfig, Band, hex, is_dfs_channel};
use super::phy::BandInfo;
use crate::{Error, Result};

/// HT capability info bits (IEEE 802.11-2020 9.4.2.55.2).
mod ht {
    pub const LDPC: u16 = 1 << 0;
    pub const CHANNEL_WIDTH_40: u16 = 1 << 1;
    pub const SGI_20: u16 = 1 << 5;
    pub const SGI_40: u16 = 1 << 6;
    pub const TX_STBC: u16 = 1 << 7;
    pub const RX_STBC_SHIFT: u16 = 8;
    pub const MAX_AMSDU_7935: u16 = 1 << 11;
}

/// VHT capability info bits (IEEE 802.11-2020 9.4.2.157.2).
mod vht {
    pub const MAX_MPDU_MASK: u32 = 0b11;
    pub const RXLDPC: u32 = 1 << 4;
    pub const SGI_80: u32 = 1 << 5;
    pub const TX_STBC: u32 = 1 << 7;
    pub const RX_STBC_SHIFT: u32 = 8;
    pub const SU_BEAMFORMEE: u32 = 1 << 12;
    pub const BEAMFORMEE_STS_SHIFT: u32 = 13;
    pub const MU_BEAMFORMEE: u32 = 1 << 20;
    pub const MAX_AMPDU_EXP_SHIFT: u32 = 23;
    pub const RX_ANTENNA_PATTERN: u32 = 1 << 28;
    pub const TX_ANTENNA_PATTERN: u32 = 1 << 29;
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Ht40 {
    Above,
    Below,
}

/// Channel layout chosen for the configuration.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct Layout {
    pub ht40: Option<Ht40>,
    /// VHT 80 MHz center channel index, when running at 80 MHz.
    pub vht80_center: Option<u8>,
}

impl Layout {
    /// A 20 MHz channel.
    pub(super) const TWENTY: Self = Self {
        ht40: None,
        vht80_center: None,
    };

    /// The channel width in MHz: 80, 40 or 20.
    pub(super) fn width_mhz(self) -> u16 {
        if self.vht80_center.is_some() {
            80
        } else if self.ht40.is_some() {
            40
        } else {
            20
        }
    }
}

/// How wide a channel the configuration asks for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Width {
    /// The widest [`layout`] the hardware and the regulatory domain allow, with the HT and
    /// VHT capability flags the hardware reports.
    Widest,
    /// 20 MHz with no HT40, VHT or capability options: the second try for a driver that
    /// refused one of them.
    Twenty,
}

/// Which side the HT40 secondary channel is on for a 5 GHz primary channel.
fn ht40_side(channel: u8) -> Option<Ht40> {
    let base = match channel {
        36..=64 => 36,
        100..=144 => 100,
        149..=177 => 149,
        _ => return None,
    };
    Some(if ((channel - base) / 4).is_multiple_of(2) {
        Ht40::Above
    } else {
        Ht40::Below
    })
}

/// The 80 MHz segment containing a 5 GHz channel: (center index, first channel).
fn vht80_segment(channel: u8) -> Option<(u8, u8)> {
    [36u8, 52, 100, 116, 132, 149, 165]
        .into_iter()
        .find(|first| (*first..*first + 16).contains(&channel))
        .map(|first| (first + 6, first))
}

/// The widest channel layout the hardware and the regulatory domain allow on the
/// configured channel (20 MHz on 2.4 GHz).
pub(super) fn layout(cfg: &ApConfig, hw: Option<&BandInfo>) -> Layout {
    if cfg.band == Band::TwoPointFourGhz {
        // 40 MHz on 2.4 GHz overlaps most of the band; stay at 20 MHz.
        return Layout::TWENTY;
    }
    // Without hardware data, assume a typical 5 GHz AP (HT40, VHT80) except on the
    // 5.9 GHz channels, which few regulatory domains open for wide channels.
    //
    // The kernel starts an access point only if no 20 MHz part of its channel is no-IR.
    // The marks follow the domain the kernel applies now, which the country the AP program
    // sets may replace: the world domain marks all of 5 GHz no-IR. So a no-IR mark on a
    // neighbour counts only when the primary channel is open, which shows the marks are the
    // country's own (US rules open 165 but not 169 to 177).
    let primary_open = hw
        .and_then(|band| band.channel(cfg.channel))
        .is_some_and(|c| !c.disabled && !c.no_ir);
    let usable = |ch: u8| match hw {
        Some(band) => band.channel(ch).is_some_and(|c| {
            let closed = c.disabled || (primary_open && c.no_ir);
            !closed
        }),
        None => ch < 165,
    };
    let ht40_hw = hw.is_none_or(|b| b.ht_cap.is_some_and(|c| c & ht::CHANNEL_WIDTH_40 != 0));
    let ht40 = ht40_side(cfg.channel).filter(|side| {
        let secondary = match side {
            Ht40::Above => cfg.channel.saturating_add(4),
            Ht40::Below => cfg.channel.saturating_sub(4),
        };
        ht40_hw && usable(cfg.channel) && usable(secondary)
    });
    let vht_hw = hw.is_none_or(|b| b.vht_cap.is_some());
    let vht80_center = vht80_segment(cfg.channel)
        .filter(|(_, first)| ht40.is_some() && vht_hw && (0..4).all(|i| usable(first + 4 * i)))
        .map(|(center, _)| center);
    Layout { ht40, vht80_center }
}

fn ht_capab(cap: Option<u16>, ht40: Option<Ht40>) -> String {
    let mut out = String::new();
    match ht40 {
        Some(Ht40::Above) => out.push_str("[HT40+]"),
        Some(Ht40::Below) => out.push_str("[HT40-]"),
        None => {}
    }
    let Some(cap) = cap else {
        return out;
    };
    let mut flag = |bit: u16, name: &str| {
        if cap & bit != 0 {
            out.push_str(name);
        }
    };
    flag(ht::LDPC, "[LDPC]");
    flag(ht::SGI_20, "[SHORT-GI-20]");
    if ht40.is_some() {
        flag(ht::SGI_40, "[SHORT-GI-40]");
    }
    flag(ht::TX_STBC, "[TX-STBC]");
    flag(ht::MAX_AMSDU_7935, "[MAX-AMSDU-7935]");
    match (cap >> ht::RX_STBC_SHIFT) & 0b11 {
        1 => out.push_str("[RX-STBC1]"),
        2 => out.push_str("[RX-STBC12]"),
        3 => out.push_str("[RX-STBC123]"),
        _ => {}
    }
    out
}

fn vht_capab(cap: u32) -> String {
    let mut out = String::new();
    match cap & vht::MAX_MPDU_MASK {
        1 => out.push_str("[MAX-MPDU-7991]"),
        2 => out.push_str("[MAX-MPDU-11454]"),
        _ => {}
    }
    let mut flag = |bit: u32, name: &str| {
        if cap & bit != 0 {
            out.push_str(name);
        }
    };
    flag(vht::RXLDPC, "[RXLDPC]");
    flag(vht::SGI_80, "[SHORT-GI-80]");
    flag(vht::TX_STBC, "[TX-STBC-2BY1]");
    flag(vht::SU_BEAMFORMEE, "[SU-BEAMFORMEE]");
    flag(vht::MU_BEAMFORMEE, "[MU-BEAMFORMEE]");
    flag(vht::RX_ANTENNA_PATTERN, "[RX-ANTENNA-PATTERN]");
    flag(vht::TX_ANTENNA_PATTERN, "[TX-ANTENNA-PATTERN]");
    match (cap >> vht::RX_STBC_SHIFT) & 0b111 {
        1 => out.push_str("[RX-STBC-1]"),
        2 => out.push_str("[RX-STBC-12]"),
        3 => out.push_str("[RX-STBC-123]"),
        4 => out.push_str("[RX-STBC-1234]"),
        _ => {}
    }
    if cap & vht::SU_BEAMFORMEE != 0 {
        let sts = ((cap >> vht::BEAMFORMEE_STS_SHIFT) & 0b111) + 1;
        if sts >= 2 {
            let _ = write!(out, "[BF-ANTENNA-{sts}]");
        }
    }
    let exp = (cap >> vht::MAX_AMPDU_EXP_SHIFT) & 0b111;
    if exp > 0 {
        let _ = write!(out, "[MAX-A-MPDU-LEN-EXP{exp}]");
    }
    out
}

/// Renders the hostapd configuration at the widest channel. `ctrl_dir` is the control socket
/// directory; `hw` is the hardware's section for `cfg.band`, when known.
#[cfg(test)]
pub(crate) fn render(cfg: &ApConfig, ctrl_dir: &Path, hw: Option<&BandInfo>) -> Result<String> {
    render_for_group(cfg, ctrl_dir, hw, 0, Width::Widest)
}

/// [`render`] at `width`, with `group` as `ctrl_interface_group`: the group hostapd gives its
/// control socket. It must be the receiver's own group (0 as root): changing a file to a
/// group the process is not in needs `CAP_CHOWN`, which a receiver run by a normal user lacks.
pub(crate) fn render_for_group(
    cfg: &ApConfig,
    ctrl_dir: &Path,
    hw: Option<&BandInfo>,
    group: u32,
    width: Width,
) -> Result<String> {
    cfg.validate()?;
    let ctrl_dir = ctrl_dir
        .to_str()
        .filter(|s| !s.contains(['\n', '\r']))
        .ok_or_else(|| {
            Error::InvalidConfig(format!(
                "runtime directory {} must be valid UTF-8 without line breaks",
                ctrl_dir.display()
            ))
        })?;
    let layout = match width {
        Width::Widest => layout(cfg, hw),
        Width::Twenty => Layout::TWENTY,
    };
    let mut c = String::with_capacity(1024);
    // `writeln!` into a String cannot fail.
    let mut line = |text: &str| {
        c.push_str(text);
        c.push('\n');
    };
    line("# Generated by carplay-net; rewritten on every start.");
    line(&format!("interface={}", cfg.interface));
    line("driver=nl80211");
    line(&format!("ctrl_interface={ctrl_dir}"));
    line(&format!("ctrl_interface_group={group}"));
    line("logger_syslog=0");
    line("logger_stdout=-1");
    line("logger_stdout_level=2");
    // ssid2 with hex needs no escaping, whatever bytes the SSID holds.
    line(&format!("ssid2={}", hex(cfg.ssid.as_bytes())));
    if !cfg.ssid.is_ascii() {
        line("utf8_ssid=1");
    }
    line("ignore_broadcast_ssid=0");
    line(&format!("country_code={}", cfg.country_code));
    line("ieee80211d=1");
    if is_dfs_channel(cfg.band, cfg.channel)
        || hw
            .and_then(|b| b.channel(cfg.channel))
            .is_some_and(|c| c.radar)
    {
        line("ieee80211h=1");
    }
    line(match cfg.band {
        Band::FiveGhz => "hw_mode=a",
        Band::TwoPointFourGhz => "hw_mode=g",
    });
    line(&format!("channel={}", cfg.channel));
    line("beacon_int=100");
    line("dtim_period=2");
    line("wmm_enabled=1");
    line("ieee80211n=1");
    let ht = match width {
        Width::Widest => ht_capab(hw.and_then(|b| b.ht_cap), layout.ht40),
        Width::Twenty => String::new(),
    };
    if !ht.is_empty() {
        line(&format!("ht_capab={ht}"));
    }
    if width == Width::Widest && cfg.band == Band::FiveGhz && hw.is_none_or(|b| b.vht_cap.is_some())
    {
        line("ieee80211ac=1");
        let (width, center) = layout.vht80_center.map_or((0, 0), |center| (1, center));
        line(&format!("vht_oper_chwidth={width}"));
        line(&format!("vht_oper_centr_freq_seg0_idx={center}"));
        if let Some(vht) = hw.and_then(|b| b.vht_cap).map(vht_capab)
            && !vht.is_empty()
        {
            line(&format!("vht_capab={vht}"));
        }
    }
    line("auth_algs=1");
    line("macaddr_acl=0");
    line("wpa=2");
    line("wpa_key_mgmt=WPA-PSK");
    line("rsn_pairwise=CCMP");
    line(&format!("wpa_passphrase={}", cfg.passphrase));
    if !cfg.vendor_elements.is_empty() {
        line(&format!("vendor_elements={}", hex(&cfg.vendor_elements)));
    }
    if !cfg.assocresp_elements.is_empty() {
        line(&format!(
            "assocresp_elements={}",
            hex(&cfg.assocresp_elements)
        ));
    }
    Ok(c)
}

#[cfg(test)]
mod tests {
    use super::super::phy::parse_iw_phy_info;
    use super::*;

    const MT7902: &str = include_str!("../../testdata/iw-phy-mt7902.txt");

    fn cfg() -> ApConfig {
        ApConfig::new("wlan0", "CarPlay-Test", "correct horse")
    }

    fn lines(text: &str) -> Vec<&str> {
        text.lines().collect()
    }

    #[test]
    fn renders_5ghz_with_mt7902_caps() {
        let phy = parse_iw_phy_info(MT7902);
        let conf = render(&cfg(), Path::new("/run/x/ctrl"), phy.band(Band::FiveGhz)).unwrap();
        let expected = "\
# Generated by carplay-net; rewritten on every start.
interface=wlan0
driver=nl80211
ctrl_interface=/run/x/ctrl
ctrl_interface_group=0
logger_syslog=0
logger_stdout=-1
logger_stdout_level=2
ssid2=436172506c61792d54657374
ignore_broadcast_ssid=0
country_code=US
ieee80211d=1
hw_mode=a
channel=36
beacon_int=100
dtim_period=2
wmm_enabled=1
ieee80211n=1
ht_capab=[HT40+][LDPC][SHORT-GI-20][SHORT-GI-40][MAX-AMSDU-7935][RX-STBC1]
ieee80211ac=1
vht_oper_chwidth=1
vht_oper_centr_freq_seg0_idx=42
vht_capab=[MAX-MPDU-11454][RXLDPC][SHORT-GI-80][SU-BEAMFORMEE][MU-BEAMFORMEE][RX-ANTENNA-PATTERN][TX-ANTENNA-PATTERN][RX-STBC-1][BF-ANTENNA-4][MAX-A-MPDU-LEN-EXP7]
auth_algs=1
macaddr_acl=0
wpa=2
wpa_key_mgmt=WPA-PSK
rsn_pairwise=CCMP
wpa_passphrase=correct horse
vendor_elements=dd0800a0400000020021
assocresp_elements=dd0800a0400000020021
";
        assert_eq!(conf, expected);
    }

    #[test]
    fn retry_at_20mhz_has_no_ht40_vht_or_capability_options() {
        let phy = parse_iw_phy_info(MT7902);
        let five = phy.band(Band::FiveGhz);
        let wide = render(&cfg(), Path::new("/run/x/ctrl"), five).unwrap();
        let conf =
            render_for_group(&cfg(), Path::new("/run/x/ctrl"), five, 0, Width::Twenty).unwrap();
        // The same network on the same channel, with HT (`ieee80211n=1`) at 20 MHz and none
        // of the lines a driver may refuse.
        let kept: Vec<&str> = lines(&wide)
            .into_iter()
            .filter(|l| !l.starts_with("ht_capab=") && !l.contains("vht") && *l != "ieee80211ac=1")
            .collect();
        assert_eq!(lines(&conf), kept);
        assert!(kept.contains(&"channel=36") && kept.contains(&"ieee80211n=1"));
        for hw in [None, five] {
            let conf = render_for_group(&cfg(), Path::new("/c"), hw, 0, Width::Twenty).unwrap();
            assert!(
                !conf.contains("ht_capab") && !conf.contains("vht"),
                "{conf}"
            );
            assert!(!conf.contains("ieee80211ac"), "{conf}");
        }
    }

    #[test]
    fn layouts_report_their_width() {
        let phy = parse_iw_phy_info(MT7902);
        let five = phy.band(Band::FiveGhz);
        assert_eq!(layout(&cfg(), five).width_mhz(), 80);
        assert_eq!(layout(&cfg(), None).width_mhz(), 80);
        // US rules: 165's neighbours are no-IR.
        let ch165 = cfg().with_band(Band::FiveGhz, 165);
        assert_eq!(layout(&ch165, five).width_mhz(), 20);
        let two = cfg().with_band(Band::TwoPointFourGhz, 6);
        assert_eq!(
            layout(&two, phy.band(Band::TwoPointFourGhz)).width_mhz(),
            20
        );
        // Hardware with HT40 and no VHT.
        let mut ht_only = five.unwrap().clone();
        ht_only.vht_cap = None;
        assert_eq!(layout(&cfg(), Some(&ht_only)).width_mhz(), 40);
        assert_eq!(Layout::TWENTY.width_mhz(), 20);
    }

    #[test]
    fn center_frequency_index_and_ht40_side_follow_the_channel() {
        let phy = parse_iw_phy_info(MT7902);
        let five = phy.band(Band::FiveGhz);
        for (channel, side, center) in [
            (36, "[HT40+]", "42"),
            (40, "[HT40-]", "42"),
            (44, "[HT40+]", "42"),
            (48, "[HT40-]", "42"),
            (149, "[HT40+]", "155"),
            (153, "[HT40-]", "155"),
            (157, "[HT40+]", "155"),
            (161, "[HT40-]", "155"),
            (100, "[HT40+]", "106"),
        ] {
            let conf = render(
                &cfg().with_band(Band::FiveGhz, channel),
                Path::new("/c"),
                five,
            )
            .unwrap();
            let l = lines(&conf);
            assert!(
                l.iter()
                    .any(|x| x.starts_with("ht_capab=") && x.contains(side)),
                "channel {channel}"
            );
            assert!(
                l.contains(&format!("vht_oper_centr_freq_seg0_idx={center}").as_str()),
                "channel {channel}"
            );
        }
    }

    #[test]
    fn dfs_channel_enables_80211h() {
        let phy = parse_iw_phy_info(MT7902);
        let conf = render(
            &cfg().with_band(Band::FiveGhz, 52),
            Path::new("/c"),
            phy.band(Band::FiveGhz),
        )
        .unwrap();
        assert!(lines(&conf).contains(&"ieee80211h=1"));
        let conf = render(&cfg(), Path::new("/c"), phy.band(Band::FiveGhz)).unwrap();
        assert!(!lines(&conf).contains(&"ieee80211h=1"));
    }

    #[test]
    fn falls_back_to_20mhz_when_wide_channels_are_unavailable() {
        // On hardware that disables 40, channel 36 has no HT40 partner and stays at 20 MHz.
        let mut phy = parse_iw_phy_info(MT7902);
        let five = phy
            .bands
            .iter_mut()
            .find(|b| b.band() == Some(Band::FiveGhz))
            .unwrap();
        for ch in &mut five.channels {
            if ch.number == 40 {
                ch.disabled = true;
            }
        }
        let conf = render(&cfg(), Path::new("/c"), phy.band(Band::FiveGhz)).unwrap();
        let l = lines(&conf);
        assert!(l.contains(&"ht_capab=[LDPC][SHORT-GI-20][MAX-AMSDU-7935][RX-STBC1]"));
        assert!(l.contains(&"vht_oper_chwidth=0"));
        assert!(l.contains(&"vht_oper_centr_freq_seg0_idx=0"));
    }

    #[test]
    fn no_ir_neighbours_of_an_open_channel_are_left_out() {
        // The rig's flags are US rules: 165 is open, 169-177 beside it are no-IR, and the
        // kernel refuses an access point whose channel covers a no-IR one. So 165 runs at
        // 20 MHz rather than HT40+ with 169 or 80 MHz over 165-177.
        let phy = parse_iw_phy_info(MT7902);
        let conf = render(
            &cfg().with_band(Band::FiveGhz, 165),
            Path::new("/c"),
            phy.band(Band::FiveGhz),
        )
        .unwrap();
        let l = lines(&conf);
        assert!(l.contains(&"ht_capab=[LDPC][SHORT-GI-20][MAX-AMSDU-7935][RX-STBC1]"));
        assert!(l.contains(&"vht_oper_chwidth=0"));
        assert!(l.contains(&"vht_oper_centr_freq_seg0_idx=0"));
    }

    #[test]
    fn no_ir_marks_on_the_primary_too_are_taken_as_the_world_domain() {
        // The world domain the kernel starts in marks every 5 GHz channel no-IR, and the
        // country hostapd sets replaces it, so those marks do not narrow the channel.
        let mut phy = parse_iw_phy_info(MT7902);
        let five = phy
            .bands
            .iter_mut()
            .find(|b| b.band() == Some(Band::FiveGhz))
            .unwrap();
        for ch in &mut five.channels {
            ch.no_ir = true;
        }
        let conf = render(&cfg(), Path::new("/c"), phy.band(Band::FiveGhz)).unwrap();
        let l = lines(&conf);
        assert!(l.iter().any(|x| x.starts_with("ht_capab=[HT40+]")));
        assert!(l.contains(&"vht_oper_chwidth=1"));
        assert!(l.contains(&"vht_oper_centr_freq_seg0_idx=42"));
    }

    #[test]
    fn renders_2ghz_at_20mhz_without_vht() {
        let phy = parse_iw_phy_info(MT7902);
        let c = cfg().with_band(Band::TwoPointFourGhz, 6);
        let conf = render(&c, Path::new("/c"), phy.band(Band::TwoPointFourGhz)).unwrap();
        let l = lines(&conf);
        assert!(l.contains(&"hw_mode=g"));
        assert!(l.contains(&"channel=6"));
        assert!(l.contains(&"ht_capab=[LDPC][SHORT-GI-20][MAX-AMSDU-7935][RX-STBC1]"));
        assert!(!conf.contains("ieee80211ac"));
        assert!(!conf.contains("HT40"));
        assert!(l.contains(&"vendor_elements=dd0800a0400000020022"));
    }

    #[test]
    fn unknown_hardware_uses_conservative_flags() {
        let conf = render(&cfg(), Path::new("/c"), None).unwrap();
        let l = lines(&conf);
        assert!(l.contains(&"ht_capab=[HT40+]"));
        assert!(l.contains(&"vht_oper_centr_freq_seg0_idx=42"));
        assert!(!conf.contains("vht_capab"));
    }

    #[test]
    fn hex_encodes_unicode_ssid_and_omits_empty_elements() {
        let mut c = cfg();
        c.ssid = "Café\n".into();
        c.vendor_elements.clear();
        c.assocresp_elements.clear();
        let conf = render(&c, Path::new("/c"), None).unwrap();
        let l = lines(&conf);
        assert!(l.contains(&"ssid2=436166c3a90a"));
        assert!(l.contains(&"utf8_ssid=1"));
        assert!(!conf.contains("vendor_elements"));
        assert!(!conf.contains("assocresp_elements"));
    }

    #[test]
    fn rejects_line_breaks_in_ctrl_dir() {
        assert!(render(&cfg(), Path::new("/run/a\nb"), None).is_err());
    }

    #[test]
    fn control_socket_group_is_the_callers() {
        let conf = render_for_group(&cfg(), Path::new("/c"), None, 1000, Width::Widest).unwrap();
        assert!(conf.contains("\nctrl_interface_group=1000\n"));
        assert!(!conf.contains("ctrl_interface_group=0"));
    }
}
