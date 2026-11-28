//! Checks run before the AP touches anything, each failing with an actionable error.

use std::fs;
use std::path::{Path, PathBuf};

use tokio::process::Command;

use super::config::{ApConfig, Backend, Band};
use super::phy::{PhyInfo, parse_iw_phy_info};
use crate::iface::{self, Ipv4Cidr};
use crate::program::{is_executable, locate};
use crate::wifi::WifiInterface;
use crate::{Error, Result};

const CAP_NET_ADMIN: u32 = 12;
const CAP_NET_RAW: u32 = 13;

/// The program that runs the access point.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Daemon {
    Hostapd,
    WpaSupplicant,
}

impl Daemon {
    /// Program name, as in `/proc/<pid>/comm`.
    pub(crate) fn name(self) -> &'static str {
        match self {
            Self::Hostapd => "hostapd",
            Self::WpaSupplicant => "wpa_supplicant",
        }
    }
}

/// What the preflight learned, for the start sequence.
#[derive(Debug)]
pub(crate) struct Preflight {
    /// Index of the interface the AP takes over; `None` when it creates a virtual one.
    pub ifindex: Option<u32>,
    pub daemon: Daemon,
    pub daemon_path: PathBuf,
    /// Hardware capabilities, when `iw` is available.
    pub phy: Option<PhyInfo>,
    /// Likely causes to mention if the AP fails to start (for example a no-IR channel).
    pub hints: Vec<String>,
}

/// Runs every check in order: configuration, interface (the parent, for a virtual
/// interface), privileges, rfkill, the AP program, hardware (AP mode, band, channel, and
/// for a virtual interface whether the radio can run it beside the parent), other AP
/// programs on the interface, address conflicts.
pub(crate) async fn run(cfg: &ApConfig) -> Result<Preflight> {
    cfg.validate()?;
    let radio_interface = cfg.parent.as_deref().unwrap_or(&cfg.interface);
    if !iface::exists(radio_interface) {
        return Err(iface::not_found(radio_interface));
    }
    if !iface::is_wireless(radio_interface) {
        return Err(Error::NotWireless(radio_interface.to_owned()));
    }
    check_privileges()?;
    check_rfkill(radio_interface)?;
    let (daemon, daemon_path) = find_daemon(cfg)?;
    if daemon == Daemon::WpaSupplicant {
        check_wpa_supplicant_version(&daemon_path).await?;
    }
    let ifindex = match cfg.parent {
        Some(_) => None,
        None => Some(iface::index(&cfg.interface)?),
    };
    let phy_name = iface::phy_name(radio_interface)?;
    let phy = probe_phy(&phy_name).await;
    let mut hints = Vec::new();
    if let Some(phy) = &phy {
        let parent = cfg
            .parent
            .as_deref()
            .map(crate::wifi::interface)
            .transpose()?;
        let wanted = super::config::channel_frequency(cfg.band, cfg.channel);
        let connected_on = parent
            .as_ref()
            .filter(|p| p.station_channel().is_some_and(|s| s.freq_mhz == wanted))
            .map(|p| p.name.as_str());
        check_hardware(cfg, phy, connected_on, &mut hints)?;
        if let Some(parent) = &parent {
            check_beside_station(cfg, phy, parent)?;
        }
    }
    if cfg.parent.is_none() {
        check_other_daemons(&cfg.interface)?;
    }
    check_addresses(cfg)?;
    Ok(Preflight {
        ifindex,
        daemon,
        daemon_path,
        phy,
        hints,
    })
}

fn capability_set(status: &str, field: &str) -> u64 {
    status
        .lines()
        .find_map(|line| line.strip_prefix(field)?.strip_prefix(':'))
        .and_then(|hex| u64::from_str_radix(hex.trim(), 16).ok())
        .unwrap_or(0)
}

fn check_privileges() -> Result<()> {
    let status = fs::read_to_string("/proc/self/status")
        .map_err(|e| Error::io("reading /proc/self/status", e))?;
    let has = |set: u64, cap: u32| set & (1u64 << cap) != 0;
    let effective = capability_set(&status, "CapEff");
    if !has(effective, CAP_NET_ADMIN) {
        return Err(Error::PermissionDenied(
            "configuring the AP interface needs CAP_NET_ADMIN, which `carplay setup` grants \
             (root also works)"
                .into(),
        ));
    }
    if !nix::unistd::geteuid().is_root() {
        let ambient = capability_set(&status, "CapAmb");
        if !has(ambient, CAP_NET_ADMIN) || !has(ambient, CAP_NET_RAW) {
            return Err(Error::PermissionDenied(
                "the access point program (hostapd or wpa_supplicant) runs as a child process \
                 and needs CAP_NET_ADMIN and CAP_NET_RAW as ambient capabilities; the \
                 receiver raises the ones `carplay setup` grants (root also works)"
                    .into(),
            ));
        }
    }
    Ok(())
}

fn check_rfkill(interface: &str) -> Result<()> {
    let phy_dir = Path::new("/sys/class/net").join(interface).join("phy80211");
    let Ok(entries) = fs::read_dir(&phy_dir) else {
        return Ok(());
    };
    for entry in entries.flatten() {
        if !entry.file_name().to_string_lossy().starts_with("rfkill") {
            continue;
        }
        let flag =
            |name: &str| fs::read_to_string(entry.path().join(name)).is_ok_and(|v| v.trim() == "1");
        if flag("hard") {
            return Err(Error::RfkillBlocked {
                interface: interface.to_owned(),
                hard: true,
            });
        }
        if flag("soft") {
            return Err(Error::RfkillBlocked {
                interface: interface.to_owned(),
                hard: false,
            });
        }
    }
    Ok(())
}

/// Finds the program for the configured backend: hostapd or wpa_supplicant, or for
/// [`Backend::Auto`] hostapd if installed, else wpa_supplicant.
pub(crate) fn find_daemon(cfg: &ApConfig) -> Result<(Daemon, PathBuf)> {
    let hostapd = || find_program("hostapd", cfg.hostapd_path.as_deref());
    let wpa_supplicant = || find_program("wpa_supplicant", cfg.wpa_supplicant_path.as_deref());
    match cfg.backend {
        Backend::Hostapd => hostapd().map(|p| (Daemon::Hostapd, p)),
        Backend::WpaSupplicant => wpa_supplicant().map(|p| (Daemon::WpaSupplicant, p)),
        Backend::Auto => match hostapd() {
            Ok(path) => Ok((Daemon::Hostapd, path)),
            Err(_) if cfg.hostapd_path.is_none() => wpa_supplicant()
                .map(|p| (Daemon::WpaSupplicant, p))
                .map_err(|_| {
                    Error::ApProgramNotFound(
                        "neither hostapd nor wpa_supplicant was found in PATH, /usr/sbin, \
                         /sbin or /usr/local/sbin; install either (wpa_supplicant comes with \
                         most Linux systems that have Wi-Fi)"
                            .into(),
                    )
                }),
            Err(e) => Err(e),
        },
    }
}

/// wpa_supplicant before 2.10 lacks `ap_assocresp_elements` (the Apple element in
/// association responses) and fails on the config.
async fn check_wpa_supplicant_version(path: &Path) -> Result<()> {
    let output = Command::new(path)
        .arg("-v")
        .output()
        .await
        .map_err(|e| Error::io(format!("running {} -v", path.display()), e))?;
    let text = String::from_utf8_lossy(&output.stdout);
    match parse_wpa_supplicant_version(&text) {
        Some(version) if version >= (2, 10) => Ok(()),
        Some((major, minor)) => Err(Error::ApProgramNotFound(format!(
            "wpa_supplicant {major}.{minor} is too old to run the access point (2.10 or later \
             is needed); install hostapd or a newer wpa_supplicant"
        ))),
        None => {
            tracing::warn!(output = %text.trim(), "could not read the wpa_supplicant version; trying anyway");
            Ok(())
        }
    }
}

/// `wpa_supplicant v2.12-hostap_2_12+` → `(2, 12)`.
fn parse_wpa_supplicant_version(text: &str) -> Option<(u32, u32)> {
    let version = text
        .split_whitespace()
        .find_map(|word| word.strip_prefix('v'))?;
    let mut parts = version.split(|c: char| !c.is_ascii_digit());
    Some((parts.next()?.parse().ok()?, parts.next()?.parse().ok()?))
}

/// Finds `name`: the configured path if given (it must be executable), else in `PATH`,
/// `/usr/sbin`, `/sbin`, `/usr/local/sbin`.
pub(crate) fn find_program(name: &str, configured: Option<&Path>) -> Result<PathBuf> {
    if let Some(path) = configured {
        return if is_executable(path) {
            Ok(path.to_path_buf())
        } else {
            Err(Error::ApProgramNotFound(format!(
                "{} does not exist or is not executable",
                path.display()
            )))
        };
    }
    locate(name).ok_or_else(|| {
        Error::ApProgramNotFound(format!(
            "{name} was not found in PATH, /usr/sbin, /sbin or /usr/local/sbin; install it \
             (for example `apt install {package}`) or choose another backend",
            package = if name == "wpa_supplicant" {
                "wpasupplicant"
            } else {
                name
            }
        ))
    })
}

async fn probe_phy(phy: &str) -> Option<PhyInfo> {
    let Some(iw) = locate("iw") else {
        tracing::warn!(%phy, "`iw` is not installed; skipping hardware checks and using conservative HT/VHT settings");
        return None;
    };
    let output = match Command::new(&iw).args(["phy", phy, "info"]).output().await {
        Ok(o) if o.status.success() => o,
        Ok(o) => {
            tracing::warn!(%phy, status = %o.status, "`iw phy info` failed; skipping hardware checks");
            return None;
        }
        Err(e) => {
            tracing::warn!(%phy, iw = %iw.display(), error = %e, "`iw` could not be run; skipping hardware checks and using conservative HT/VHT settings");
            return None;
        }
    };
    let mut info = parse_iw_phy_info(&String::from_utf8_lossy(&output.stdout));
    if info.name.is_empty() {
        phy.clone_into(&mut info.name);
    }
    Some(info)
}

fn band_name(band: Band) -> &'static str {
    match band {
        Band::TwoPointFourGhz => "2.4 GHz",
        Band::FiveGhz => "5 GHz",
    }
}

/// `connected_on` names the parent when the access point uses the channel of the network
/// that parent is connected to, so the channel is that network's and not the AP's to pick.
fn check_hardware(
    cfg: &ApConfig,
    phy: &PhyInfo,
    connected_on: Option<&str>,
    hints: &mut Vec<String>,
) -> Result<()> {
    if !phy.supports_ap {
        return Err(Error::ApModeUnsupported {
            interface: cfg.interface.clone(),
            phy: phy.name.clone(),
        });
    }
    let Some(band) = phy.band(cfg.band) else {
        return Err(Error::InvalidConfig(format!(
            "{} has no {} radio; use the other band",
            phy.name,
            band_name(cfg.band)
        )));
    };
    let Some(channel) = band.channel(cfg.channel) else {
        let available: Vec<String> = band
            .channels
            .iter()
            .filter(|c| !c.disabled)
            .map(|c| c.number.to_string())
            .collect();
        return Err(Error::InvalidConfig(format!(
            "{} does not support {} channel {}; enabled channels: {}",
            phy.name,
            band_name(cfg.band),
            cfg.channel,
            available.join(", ")
        )));
    };
    // Regulatory flags reflect the current domain; hostapd sets country_code first, which
    // may lift them, so these are hints rather than errors.
    if channel.disabled {
        hints.push(format!(
            "channel {} is disabled in the current regulatory domain; check that \
             country_code={} is right for this location, or pick another channel",
            cfg.channel, cfg.country_code
        ));
    }
    if channel.no_ir {
        let remedy = match connected_on {
            Some(parent) => format!(
                "It is the channel of the network `{parent}` is connected to, which the access \
                 point shares: move that network to another channel, or give the receiver the \
                 interface to itself (the host leaves its Wi-Fi network while it runs)"
            ),
            None => format!(
                "Pick another channel; `iw phy {} channels` lists the flags",
                phy.name
            ),
        };
        hints.push(format!(
            "channel {} is marked no-IR (no beaconing allowed) in the current regulatory \
             domain; some drivers (for example Intel's LAR) never allow AP mode there. {remedy}",
            cfg.channel
        ));
    }
    if channel.radar {
        tracing::info!(
            channel = cfg.channel,
            "DFS channel: the access point must listen for radar for 60 s or more before it starts"
        );
    }
    Ok(())
}

/// The interfaces a hostapd command line serves: `-i` lists and `interface=` lines in its
/// config files.
fn hostapd_interfaces(args: &[String]) -> Vec<String> {
    let mut found = Vec::new();
    let mut iter = args.iter().skip(1);
    while let Some(arg) = iter.next() {
        let list = if arg == "-i" {
            iter.next().cloned()
        } else if let Some(list) = arg.strip_prefix("-i") {
            Some(list.to_owned())
        } else if arg.starts_with('-') {
            None
        } else {
            // Config files (and values of other options; reading those finds nothing).
            if let Ok(text) = fs::read_to_string(arg) {
                found.extend(
                    text.lines()
                        .filter_map(|l| l.trim().strip_prefix("interface="))
                        .map(str::to_owned),
                );
            }
            None
        };
        if let Some(list) = list {
            found.extend(list.split(',').map(str::to_owned));
        }
    }
    found
}

/// Fails if a hostapd or wpa_supplicant we did not start already runs on `interface`
/// (named on its command line or, for hostapd, in its config). Our own leftovers (config
/// under a `carplay-net-<iface>` runtime directory) are reclaimed later instead. A
/// wpa_supplicant that NetworkManager drives over D-Bus is not named anywhere; handing the
/// interface over to us makes NetworkManager release it.
fn check_other_daemons(interface: &str) -> Result<()> {
    let own_marker = format!("carplay-net-{interface}/");
    let Ok(entries) = fs::read_dir("/proc") else {
        return Ok(());
    };
    for entry in entries.flatten() {
        let Ok(pid) = entry.file_name().to_string_lossy().parse::<u32>() else {
            continue;
        };
        if pid == std::process::id() {
            continue;
        }
        let comm = fs::read_to_string(entry.path().join("comm")).unwrap_or_default();
        let comm = comm.trim();
        if comm != "hostapd" && comm != "wpa_supplicant" {
            continue;
        }
        let Ok(raw) = fs::read(entry.path().join("cmdline")) else {
            continue;
        };
        let args: Vec<String> = raw
            .split(|b| *b == 0)
            .filter(|a| !a.is_empty())
            .map(|a| String::from_utf8_lossy(a).into_owned())
            .collect();
        if args.iter().any(|a| a.contains(&own_marker)) {
            continue;
        }
        if hostapd_interfaces(&args).iter().any(|i| i == interface) {
            return Err(Error::InterfaceBusy(format!(
                "{comm} (pid {pid}: `{}`) is already running on `{interface}`; stop it \
                 first (for example `sudo kill {pid}`), or use another interface",
                args.join(" ")
            )));
        }
    }
    Ok(())
}

/// For a virtual interface: the radio must be able to run an access point next to the
/// parent, and on a radio that is on one channel at a time, the AP must use the channel of
/// the network the parent is connected to.
fn check_beside_station(cfg: &ApConfig, phy: &PhyInfo, parent: &WifiInterface) -> Result<()> {
    let Some(channels) = phy.ap_beside_station() else {
        return Err(Error::Unsupported(format!(
            "{} cannot run an access point while `{}` uses it as a Wi-Fi client; give the \
             receiver the interface to itself (the host leaves its Wi-Fi network while it \
             runs), or add a second Wi-Fi adapter",
            phy.name, parent.name
        )));
    };
    if channels >= 2 {
        return Ok(());
    }
    if let Some(station) = parent.station_channel() {
        let wanted = super::config::channel_frequency(cfg.band, cfg.channel);
        if station.freq_mhz != wanted {
            let on = station.band_channel().map_or_else(
                || format!("{} MHz", station.freq_mhz),
                |(_, ch)| format!("channel {ch}"),
            );
            return Err(Error::Unsupported(format!(
                "`{}` is connected on {on} and {} can be on one channel at a time, so the \
                 access point must use {on} as well (it was asked for channel {})",
                parent.name, phy.name, cfg.channel
            )));
        }
    }
    Ok(())
}

fn check_addresses(cfg: &ApConfig) -> Result<()> {
    let ours = Ipv4Cidr {
        address: cfg.address,
        prefix_len: cfg.prefix_len,
    };
    for (name, other) in iface::all_ipv4_addresses()? {
        if name == cfg.interface || other.address.is_loopback() {
            continue;
        }
        if other.address == cfg.address {
            return Err(Error::AddressConflict(format!(
                "{} is already assigned to `{name}`; choose another AP address",
                cfg.address
            )));
        }
        if ours.overlaps(other) {
            return Err(Error::AddressConflict(format!(
                "AP subnet {}/{} overlaps {other} on `{name}`; choose a different AP subnet",
                ours.network(),
                cfg.prefix_len
            )));
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_capability_sets() {
        let status = "Name:\tx\nCapInh:\t0000000000000000\nCapEff:\t000001ffffffffff\nCapAmb:\t0000000000003000\n";
        assert_eq!(capability_set(status, "CapEff"), 0x1ff_ffff_ffff);
        assert_eq!(capability_set(status, "CapAmb"), 0x3000);
        assert_eq!(capability_set(status, "CapBnd"), 0);
    }

    #[test]
    fn finds_interfaces_in_hostapd_command_lines() {
        let dir = std::env::temp_dir().join(format!("carplay-net-pf-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let conf = dir.join("h.conf");
        fs::write(&conf, "driver=nl80211\ninterface=wlan7\n").unwrap();
        let args = |v: &[&str]| v.iter().map(|s| (*s).to_owned()).collect::<Vec<_>>();
        assert_eq!(
            hostapd_interfaces(&args(&["hostapd", "-B", conf.to_str().unwrap()])),
            vec!["wlan7"]
        );
        assert_eq!(
            hostapd_interfaces(&args(&["hostapd", "-i", "wlan1,wlan2", "x.conf"])),
            vec!["wlan1", "wlan2"]
        );
        assert_eq!(
            hostapd_interfaces(&args(&["hostapd", "-iwlan3"])),
            vec!["wlan3"]
        );
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn hardware_checks() {
        let phy = parse_iw_phy_info(include_str!("../../testdata/iw-phy-mt7902.txt"));
        let cfg = ApConfig::new("wlan0", "x", "12345678");
        let mut hints = Vec::new();
        check_hardware(&cfg, &phy, None, &mut hints).unwrap();
        assert_eq!(hints, Vec::<String>::new());

        let cfg169 = cfg.clone().with_band(Band::FiveGhz, 169);
        check_hardware(&cfg169, &phy, None, &mut hints).unwrap();
        assert!(hints[0].contains("no-IR"));
        assert!(hints[0].contains("Pick another channel"), "{}", hints[0]);

        // Beside a connection on that channel, the channel is the network's, not ours.
        let mut beside = Vec::new();
        check_hardware(&cfg169, &phy, Some("wlan0"), &mut beside).unwrap();
        assert!(beside[0].contains("no-IR"));
        assert!(
            beside[0].contains("the network `wlan0` is connected to"),
            "{}",
            beside[0]
        );
        assert!(!beside[0].contains("Pick another channel"), "{}", beside[0]);

        let mut no_ap = phy.clone();
        no_ap.supports_ap = false;
        assert!(matches!(
            check_hardware(&cfg, &no_ap, None, &mut hints),
            Err(Error::ApModeUnsupported { .. })
        ));

        let mut no_144 = phy;
        for band in &mut no_144.bands {
            band.channels.retain(|c| c.number != 144);
        }
        let err = check_hardware(
            &cfg.with_band(Band::FiveGhz, 144),
            &no_144,
            None,
            &mut hints,
        )
        .unwrap_err();
        assert!(err.to_string().contains("enabled channels: 36, 40"));
    }

    #[test]
    fn configured_program_paths_must_be_executable() {
        assert!(matches!(
            find_program("hostapd", Some(Path::new("/nonexistent/hostapd"))),
            Err(Error::ApProgramNotFound(_))
        ));
        assert_eq!(
            find_program("hostapd", Some(Path::new("/bin/sh"))).unwrap(),
            Path::new("/bin/sh")
        );
        let mut cfg = ApConfig::new("wlan0", "x", "12345678");
        cfg.backend = Backend::WpaSupplicant;
        cfg.wpa_supplicant_path = Some("/bin/sh".into());
        assert_eq!(
            find_daemon(&cfg).unwrap(),
            (Daemon::WpaSupplicant, PathBuf::from("/bin/sh"))
        );
        // Auto with a broken hostapd path is an error, not a silent fallback.
        cfg.backend = Backend::Auto;
        cfg.hostapd_path = Some("/nonexistent/hostapd".into());
        assert!(find_daemon(&cfg).is_err());
    }

    #[test]
    fn reads_wpa_supplicant_versions() {
        assert_eq!(
            parse_wpa_supplicant_version("wpa_supplicant v2.12-hostap_2_12+\nCopyright"),
            Some((2, 12))
        );
        assert_eq!(
            parse_wpa_supplicant_version("wpa_supplicant v2.9"),
            Some((2, 9))
        );
        assert_eq!(parse_wpa_supplicant_version("nothing here"), None);
    }

    #[test]
    fn virtual_interface_needs_a_combination_and_the_parent_channel() {
        use crate::wifi::{ChannelWidth, InterfaceKind, OperatingChannel};
        let phy = parse_iw_phy_info(include_str!("../../testdata/iw-phy-mt7902.txt"));
        let mut cfg = ApConfig::new("carplay0", "x", "12345678");
        cfg.parent = Some("wlan0".into());
        let mut parent = WifiInterface {
            index: 3,
            name: "wlan0".into(),
            kind: InterfaceKind::Station,
            wiphy: 0,
            mac: None,
            channel: None,
            ssid: None,
        };
        // Not connected: any channel.
        check_beside_station(&cfg, &phy, &parent).unwrap();
        parent.channel = Some(OperatingChannel {
            freq_mhz: 5745,
            width: ChannelWidth::Mhz80,
            center_freq1_mhz: Some(5775),
        });
        let err = check_beside_station(&cfg, &phy, &parent).unwrap_err();
        assert!(err.to_string().contains("channel 149"), "{err}");
        check_beside_station(&cfg.clone().with_band(Band::FiveGhz, 149), &phy, &parent).unwrap();
        let mut single = phy;
        single.combinations.clear();
        assert!(matches!(
            check_beside_station(&cfg, &single, &parent),
            Err(Error::Unsupported(_))
        ));
    }
}
