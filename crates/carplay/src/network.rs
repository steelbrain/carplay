//! Which network the iPhone uses, and where the receiver's own Wi-Fi network runs.
//!
//! [`decide`] picks the network: the receiver's own access point when this computer can
//! run one, else (with `wifi.mode = "auto"`, the default) the network the computer is on,
//! if that works without settings ([`Shared`]); `wifi.mode` can force either. [`plan`]
//! places the access point: which interface, whether beside the host's own Wi-Fi
//! connection (on a virtual interface, on that connection's channel) or on an interface of
//! its own, on which band and channel, and with which regulatory country (both chosen by
//! [`carplay_net::radio`] unless configured).
//!
//! Both are pure functions of the configuration and what the system reports ([`OwnAp`],
//! the Wi-Fi interfaces, the radios' regulatory facts), so they are unit-tested without
//! hardware. `carplay check`, the home screen's problems and the receiver itself decide
//! through `choose`.

use std::fmt;

use anyhow::{Result, bail};
use carplay_net::ap::Band;
use carplay_net::radio::{self, ChannelChoice, Country, CountrySource, RadioFacts};
use carplay_net::wifi::{InterfaceKind, WifiInterface};

use crate::config::{Config, WifiBackend, WifiMode};
use crate::shared::Shared;

/// Why this computer cannot run the receiver's own access point.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Blocker {
    /// No Wi-Fi interface it can run on (the reason from [`plan`]).
    Interface(String),
    /// The program that runs it is not installed: the backend that was wanted.
    Program(WifiBackend),
    /// The Wi-Fi radio is switched off (rfkill).
    RadioOff(RadioOff),
    /// It was started and failed (the error).
    Failed(String),
}

impl fmt::Display for Blocker {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Interface(reason) => f.write_str(reason),
            Self::Program(WifiBackend::Auto) => f.write_str(
                "neither hostapd nor wpa_supplicant is installed, and one of them runs \
                 CarPlay's own Wi-Fi network",
            ),
            Self::Program(WifiBackend::Hostapd) => {
                f.write_str("hostapd is not installed (wifi.backend = \"hostapd\")")
            }
            Self::Program(WifiBackend::WpaSupplicant) => {
                f.write_str("wpa_supplicant is not installed (wifi.backend = \"wpa_supplicant\")")
            }
            Self::RadioOff(RadioOff { radio, hard: true }) => {
                write!(f, "Wi-Fi is switched off in hardware ({radio})")
            }
            Self::RadioOff(RadioOff { radio, hard: false }) => {
                write!(f, "Wi-Fi is turned off ({radio}: rfkill or airplane mode)")
            }
            Self::Failed(err) => write!(f, "CarPlay's own Wi-Fi network did not start: {err}"),
        }
    }
}

/// A Wi-Fi radio switched off.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RadioOff {
    /// Its rfkill name (`phy0`).
    pub radio: String,
    /// Off in hardware (a switch or key), rather than in software.
    pub hard: bool,
}

/// What this computer has for the receiver's own access point (see `own_ap`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OwnAp {
    /// Where it would run, or why nowhere.
    pub plan: Result<Plan, String>,
    /// The program that would run it (`hostapd (/usr/sbin/hostapd)`), or the backend
    /// wanted when it is not installed.
    pub program: Result<String, WifiBackend>,
    /// The Wi-Fi radio it would run on (any, without a plan) is switched off.
    pub radio_off: Option<RadioOff>,
    /// It was started this run and failed.
    pub failed: Option<String>,
}

impl OwnAp {
    /// What stops it, most basic first; empty when it can run.
    pub fn blockers(&self) -> Vec<Blocker> {
        let mut blockers = Vec::new();
        if let Err(reason) = &self.plan {
            blockers.push(Blocker::Interface(reason.clone()));
        }
        if let Err(backend) = self.program {
            blockers.push(Blocker::Program(backend));
        }
        if let Some(off) = &self.radio_off {
            blockers.push(Blocker::RadioOff(off.clone()));
        }
        if let Some(err) = &self.failed {
            blockers.push(Blocker::Failed(err.clone()));
        }
        blockers
    }
}

/// The network the iPhone uses.
#[derive(Debug)]
pub enum Choice {
    /// The receiver's own access point.
    OwnAp(Plan),
    /// The network this computer is on: asked for (`wifi.mode = "shared"`, no `fallback`),
    /// or chosen because the receiver's own cannot run here (`fallback` says why).
    Shared {
        /// That network.
        shared: Shared,
        /// Why not the receiver's own network; empty with `wifi.mode = "shared"`.
        fallback: Vec<Blocker>,
    },
}

/// Neither network can be used. The message leads with what this computer is missing for
/// the receiver's own network.
#[derive(Debug)]
pub struct NoNetwork {
    /// Why not the receiver's own network.
    pub blockers: Vec<Blocker>,
    /// Why not the network this computer is on (`wifi.mode = "auto"` only).
    pub shared: Option<anyhow::Error>,
}

impl fmt::Display for NoNetwork {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let reasons: Vec<String> = self.blockers.iter().map(ToString::to_string).collect();
        f.write_str(&reasons.join("; "))?;
        if let Some(err) = &self.shared {
            write!(
                f,
                ". The network this computer is on cannot be used instead: {}",
                crate::shared::plain_reason(err)
            )?;
        }
        Ok(())
    }
}

impl std::error::Error for NoNetwork {}

/// Decides which network the iPhone uses. `discover` reads the network this computer is
/// on; it is called only when that network may be used: with `wifi.mode = "shared"`, and
/// with `"auto"` when the receiver's own network cannot run. `"dedicated"` and `"virtual"`
/// never fall back. A failure is a [`NoNetwork`], except with `"shared"`, where it is
/// `discover`'s own error.
pub fn decide(
    mode: WifiMode,
    own_ap: &OwnAp,
    discover: impl FnOnce() -> Result<Shared>,
) -> Result<Choice> {
    if mode == WifiMode::Shared {
        return Ok(Choice::Shared {
            shared: discover()?,
            fallback: Vec::new(),
        });
    }
    let blockers = own_ap.blockers();
    if blockers.is_empty()
        && let Ok(plan) = &own_ap.plan
    {
        return Ok(Choice::OwnAp(plan.clone()));
    }
    if mode != WifiMode::Auto {
        return Err(NoNetwork {
            blockers,
            shared: None,
        }
        .into());
    }
    match discover() {
        Ok(shared) => Ok(Choice::Shared {
            shared,
            fallback: blockers,
        }),
        Err(err) => Err(NoNetwork {
            blockers,
            shared: Some(err),
        }
        .into()),
    }
}

/// [`decide`] with the network this computer is on as `Shared::discover` reads it. On
/// `"auto"`'s fallback that is the interface carrying the default route, since
/// `wifi.interface` names the access point's interface there.
#[cfg(target_os = "linux")]
pub fn choose(config: &Config, own_ap: &OwnAp) -> Result<Choice> {
    decide(config.wifi.mode, own_ap, || {
        if config.wifi.mode == WifiMode::Shared {
            Shared::discover(config)
        } else {
            let mut fallback = config.clone();
            fallback.wifi.interface = None;
            Shared::discover(&fallback)
        }
    })
}

/// Reads what this computer has for the receiver's own access point: the Wi-Fi interfaces
/// and their radios' regulatory facts ([`plan`]; with `beside`, the receiver already runs
/// beside that interface and keeps doing so), the program, the radio's rfkill state.
/// `failed` is a start that failed this run.
#[cfg(target_os = "linux")]
pub fn own_ap(config: &Config, beside: Option<&str>, failed: Option<&str>) -> OwnAp {
    let plan = carplay_net::wifi::interfaces()
        .map_err(|err| format!("the Wi-Fi interfaces cannot be listed ({err})"))
        .and_then(|interfaces| {
            let mut radios = RadioFacts::read(interfaces.iter().map(|w| w.wiphy));
            radios.self_set = crate::state::self_set_country(&config.state_dir());
            replan(config, beside, &interfaces, &radios).map_err(|err| format!("{err:#}"))
        });
    let radio = plan.as_ref().ok().map(|plan| {
        plan.parent
            .clone()
            .unwrap_or_else(|| plan.interface.clone())
    });
    OwnAp {
        program: ap_program(config.wifi.backend),
        radio_off: radio_off(radio.as_deref()),
        failed: failed.map(str::to_owned),
        plan,
    }
}

/// [`plan`] for a start of the receiver's own network; with `beside`, the host's interface
/// it already ran beside, it runs beside that one again (on a virtual interface, so the
/// host keeps its Wi-Fi). An adapter that is gone, or came back under another name (plugged
/// into another port), is not looked for by its old name: the plan runs beside a connected
/// interface, as `wifi.mode = "virtual"` chooses one.
pub fn replan(
    config: &Config,
    beside: Option<&str>,
    interfaces: &[WifiInterface],
    radios: &RadioFacts,
) -> Result<Plan> {
    let Some(parent) = beside else {
        return plan(config, interfaces, radios);
    };
    let mut sticky = config.clone();
    sticky.wifi.mode = WifiMode::Virtual;
    if interfaces.iter().any(|w| w.name == parent) {
        sticky.wifi.interface = Some(parent.to_owned());
    }
    plan(&sticky, interfaces, radios)
}

/// The program that runs the access point for `backend`, as `name (path)`, or `backend`
/// when it is not installed.
pub fn ap_program(backend: WifiBackend) -> Result<String, WifiBackend> {
    let found = |name: &str| {
        crate::system::find_program(name).map(|path| format!("{name} ({})", path.display()))
    };
    match backend {
        WifiBackend::Auto => found("hostapd").or_else(|| found("wpa_supplicant")),
        WifiBackend::Hostapd => found("hostapd"),
        WifiBackend::WpaSupplicant => found("wpa_supplicant"),
    }
    .ok_or(backend)
}

/// The rfkill block on the radio under Wi-Fi interface `interface`, or on any Wi-Fi radio
/// without one (or when its radio cannot be read).
#[cfg(target_os = "linux")]
fn radio_off(interface: Option<&str>) -> Option<RadioOff> {
    let phy = interface
        .and_then(|interface| {
            std::fs::read_to_string(
                std::path::Path::new("/sys/class/net")
                    .join(interface)
                    .join("phy80211/name"),
            )
            .ok()
        })
        .map(|s| s.trim().to_owned())
        .filter(|phy| !phy.is_empty());
    crate::system::rfkill_switches()
        .into_iter()
        .filter(|s| s.kind == "wlan")
        .filter(|s| phy.as_deref().is_none_or(|phy| s.name == phy))
        .find(|s| s.soft || s.hard)
        .map(|s| RadioOff {
            radio: s.name,
            hard: s.hard,
        })
}

/// Where and how to run the access point.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Plan {
    /// The interface the access point runs on (created when `parent` is set).
    pub interface: String,
    /// The host's interface the access point runs beside, on a virtual interface.
    pub parent: Option<String>,
    /// Band.
    pub band: Band,
    /// Channel.
    pub channel: u8,
    /// Why this channel, for the log and `carplay check`.
    pub channel_reason: String,
    /// The regulatory country the access point sets, and where it came from. `None` on
    /// the network this computer is on, where the receiver runs no access point.
    pub country: Option<Country>,
    /// One sentence for the log saying what was chosen and why.
    pub summary: String,
}

/// `country` for the log and `carplay check`, naming `wifi.country` where it applies.
pub fn country_text(country: &Country) -> String {
    match &country.source {
        CountrySource::Configured => format!("{} (wifi.country)", country.code),
        CountrySource::Guess(_) => format!("{country}; wifi.country sets it"),
        _ => country.to_string(),
    }
}

/// The end of a plan's summary when its network is on 2.4 GHz (Apple's statements).
const ON_2GHZ: &str = "; the network is on 2.4 GHz: iPhones accept it, but Apple recommends 5 GHz \
                       and asks for Bluetooth to be off during a 2.4 GHz session";

fn ssid_text(wifi: &WifiInterface) -> String {
    wifi.ssid.as_deref().map_or_else(
        || "its network".to_owned(),
        |s| format!("\"{}\"", String::from_utf8_lossy(s)),
    )
}

/// Chooses the interface, mode, band, channel and country. `interfaces` are the Wi-Fi
/// interfaces present (any kind; the virtual interface left over from a crash is
/// ignored); `radios` is what the kernel and the system report for the country and the
/// channel ([`carplay_net::radio`]). Beside a connected interface the channel is that
/// network's; otherwise `wifi.channel` / `wifi.band_2ghz`, else the radio's first open
/// channel.
pub fn plan(config: &Config, interfaces: &[WifiInterface], radios: &RadioFacts) -> Result<Plan> {
    let virtual_name = crate::config::VIRTUAL_INTERFACE;
    let usable: Vec<&WifiInterface> = interfaces
        .iter()
        .filter(|w| w.name != virtual_name)
        .filter(|w| matches!(w.kind, InterfaceKind::Station | InterfaceKind::AccessPoint))
        .collect();
    let mode = config.wifi.mode;
    if mode == WifiMode::Shared {
        bail!("wifi.mode = \"shared\" runs no access point; there is nothing to plan");
    }
    let found = if let Some(name) = &config.wifi.interface {
        usable.iter().find(|w| w.name == *name)
    } else {
        let connected = |w: &&&WifiInterface| w.station_channel().is_some();
        let preferred = match mode {
            WifiMode::Virtual => usable.iter().find(connected),
            WifiMode::Auto | WifiMode::Dedicated | WifiMode::Shared => {
                usable.iter().find(|w| !connected(w))
            }
        };
        preferred.or_else(|| usable.first())
    };
    let Some(&chosen) = found else {
        match &config.wifi.interface {
            Some(name) => bail!(
                "wifi.interface {name} is not a Wi-Fi interface here (found: {})",
                names(&usable)
            ),
            None => bail!("this computer has no Wi-Fi interface for CarPlay's own network"),
        }
    };
    let station = chosen.station_channel();
    let beside = match mode {
        WifiMode::Dedicated | WifiMode::Shared => false,
        WifiMode::Virtual => true,
        WifiMode::Auto => station.is_some(),
    };
    let country = radios.country(config.wifi.country.as_deref(), Some(chosen.wiphy));
    // The channel when the access point is not tied to a connection's.
    let own_channel = || -> Result<ChannelChoice> {
        if let Some((band, channel, keys)) = config.channel_override() {
            return Ok(ChannelChoice {
                band,
                channel,
                reason: format!("set by {keys}"),
            });
        }
        radios
            .channel(chosen.wiphy, &country.code)
            .map_err(|reason| {
                anyhow::anyhow!("{} cannot run CarPlay's network: {reason}", chosen.name)
            })
    };
    if !beside {
        let choice = own_channel()?;
        let mut summary = match station {
            Some(_) => format!(
                "using {} for CarPlay's network (wifi.mode = \"dedicated\"); it leaves {} \
                 while the receiver runs",
                chosen.name,
                ssid_text(chosen)
            ),
            None => format!(
                "using {} for CarPlay's network; it is not connected to a network",
                chosen.name
            ),
        };
        if choice.band == Band::TwoPointFourGhz {
            summary.push_str(ON_2GHZ);
        }
        return Ok(Plan {
            interface: chosen.name.clone(),
            parent: None,
            band: choice.band,
            channel: choice.channel,
            channel_reason: choice.reason,
            country: Some(country),
            summary,
        });
    }
    let Some(station) = station else {
        let choice = own_channel()?;
        let mut summary = format!(
            "CarPlay's network runs on {virtual_name} beside {}, which is not connected to a \
             network; while it runs, {} can only join networks on channel {}",
            chosen.name, chosen.name, choice.channel
        );
        if choice.band == Band::TwoPointFourGhz {
            summary.push_str(ON_2GHZ);
        }
        return Ok(Plan {
            interface: virtual_name.to_owned(),
            parent: Some(chosen.name.clone()),
            band: choice.band,
            channel: choice.channel,
            summary,
            channel_reason: choice.reason,
            country: Some(country),
        });
    };
    let dedicated_hint = "set wifi.mode = \"dedicated\" to use the interface for CarPlay alone \
                          (the host leaves its Wi-Fi network while the receiver runs), or add a \
                          second Wi-Fi adapter";
    let Some((band, channel)) = station.band_channel() else {
        let why = if station.freq_mhz >= 5925 {
            "where an access point cannot run beside it (6 GHz needs WPA3, which CarPlay's \
             handoff does not use); connect the host on 2.4 or 5 GHz"
        } else {
            "a channel CarPlay's network does not run on (it uses 2.4 GHz channels 1 to 13 \
             and the 5 GHz channels); connect the host on one of those"
        };
        bail!(
            "{} is connected to {} at {} MHz, {why}, or {dedicated_hint}",
            chosen.name,
            ssid_text(chosen),
            station.freq_mhz
        );
    };
    if station.is_dfs() {
        bail!(
            "{} is connected to {} on channel {channel}, a radar (DFS) channel where Wi-Fi \
             hardware cannot start an access point beside the connection; move that network \
             to channel 36 to 48 or 149 to 165, or {dedicated_hint}",
            chosen.name,
            ssid_text(chosen)
        );
    }
    if no_ir(radios, chosen.wiphy, station.freq_mhz, &country.code) {
        bail!(
            "{} is connected to {} on channel {channel}, which the radio marks no-IR under \
             {}: no access point may start there; {dedicated_hint}",
            chosen.name,
            ssid_text(chosen),
            country.code
        );
    }
    let mut summary = format!(
        "{} stays on {}; CarPlay's network runs beside it on {virtual_name}, channel {channel} \
         (the radio is on one channel at a time)",
        chosen.name,
        ssid_text(chosen)
    );
    if config.wifi.channel.is_some_and(|c| c != channel) || config.wifi.band_2ghz {
        summary.push_str("; wifi.channel and wifi.band_2ghz do not apply beside a connection");
    }
    if band == Band::TwoPointFourGhz {
        summary.push_str(ON_2GHZ);
    }
    Ok(Plan {
        interface: virtual_name.to_owned(),
        parent: Some(chosen.name.clone()),
        band,
        channel,
        channel_reason: format!(
            "the channel of {} that {} is connected to (the radio is on one channel at a time)",
            ssid_text(chosen),
            chosen.name
        ),
        country: Some(country),
        summary,
    })
}

/// Whether radio `wiphy` marks the channel at `freq_mhz` no-IR, counted as
/// [`carplay_net::radio::choose_channel`] counts it: only when the radio manages its own
/// regulatory domain or the kernel already applies `country` (the marks follow the
/// kernel's current domain, and the access point sets `country` before it starts).
fn no_ir(radios: &RadioFacts, wiphy: u32, freq_mhz: u32, country: &str) -> bool {
    radio::no_ir_marks_apply(radio::governing(&radios.domains, wiphy), country)
        && radios
            .channels
            .iter()
            .filter(|(radio, _)| *radio == wiphy)
            .filter_map(|(_, channels)| channels.as_ref().ok())
            .flatten()
            .any(|c| c.freq_mhz == freq_mhz && c.no_ir)
}

fn names(interfaces: &[&WifiInterface]) -> String {
    if interfaces.is_empty() {
        "none".to_owned()
    } else {
        interfaces
            .iter()
            .map(|w| w.name.as_str())
            .collect::<Vec<_>>()
            .join(", ")
    }
}

#[cfg(test)]
mod tests {
    use carplay_net::radio::{RadioChannel, RegDomain, TimeZone};
    use carplay_net::wifi::{ChannelWidth, OperatingChannel};

    use super::*;

    fn wifi(name: &str, freq: Option<u32>) -> WifiInterface {
        WifiInterface {
            index: 3,
            name: name.into(),
            kind: InterfaceKind::Station,
            wiphy: 0,
            mac: None,
            channel: freq.map(|freq_mhz| OperatingChannel {
                freq_mhz,
                width: ChannelWidth::Mhz80,
                center_freq1_mhz: None,
            }),
            ssid: freq.map(|_| b"home".to_vec()),
        }
    }

    fn config(text: &str) -> Config {
        let config: Config = toml::from_str(text).unwrap();
        config.validate().unwrap();
        config
    }

    /// A channel as nl80211 lists it: `n` no-IR, `r` radar, `d` disabled.
    fn channel(freq_mhz: u32, flags: &str) -> RadioChannel {
        RadioChannel {
            freq_mhz,
            disabled: flags.contains('d'),
            no_ir: flags.contains('n'),
            radar: flags.contains('r'),
        }
    }

    /// Radio 0 with both bands (some 5 GHz channels marked `five`), under kernel domain
    /// `domain`, in time zone Europe/Berlin.
    fn radio(domain: &str, five: &str) -> RadioFacts {
        let mut channels: Vec<RadioChannel> =
            [2412, 2437, 2462].iter().map(|&f| channel(f, "")).collect();
        channels.extend([5180, 5200, 5220, 5240, 5745, 5765].map(|f| channel(f, five)));
        channels.push(channel(5260, "r"));
        RadioFacts {
            domains: vec![RegDomain {
                alpha2: domain.into(),
                wiphy: None,
                self_managed: false,
            }],
            time_zone: Some(TimeZone {
                zone: "Europe/Berlin".into(),
                countries: vec!["DE".into()],
            }),
            channels: vec![(0, Ok(channels))],
            self_set: None,
        }
    }

    /// The kernel applies US and the radio may start an access point anywhere on 5 GHz
    /// without radar detection.
    fn radios() -> RadioFacts {
        radio("US", "")
    }

    #[test]
    fn auto_keeps_a_connected_host_online() {
        let plan = plan_for("", &[wifi("wlan0", Some(5745))]);
        assert_eq!(plan.interface, "carplay0");
        assert_eq!(plan.parent.as_deref(), Some("wlan0"));
        assert_eq!((plan.band, plan.channel), (Band::FiveGhz, 149));
        assert!(plan.summary.contains("\"home\""), "{}", plan.summary);
        // The connection's channel wins over the radio's first open one.
        assert_eq!(
            plan.channel_reason,
            "the channel of \"home\" that wlan0 is connected to (the radio is on one channel \
             at a time)"
        );
        assert_eq!(plan.country.map(|c| c.code), Some("US".to_owned()));
    }

    #[test]
    fn country_and_channel_decide_themselves() {
        let idle = [wifi("wlan0", None)];
        let us = plan_for("", &idle);
        assert_eq!((us.band, us.channel), (Band::FiveGhz, 36));
        assert_eq!(us.channel_reason, "36 is open for an access point under US");
        let country = us.country.unwrap();
        assert_eq!(
            country_text(&country),
            "US (the kernel's regulatory domain)"
        );
        // Fresh boot: the kernel is on the world domain, which marks 5 GHz no-IR; the
        // time zone names the country, which the access point sets before it starts.
        let world = plan(&config(""), &idle, &radio("00", "n")).unwrap();
        assert_eq!((world.band, world.channel), (Band::FiveGhz, 36));
        assert_eq!(world.country.as_ref().map(|c| c.code.as_str()), Some("DE"));
        assert!(
            world.channel_reason.contains("00"),
            "{}",
            world.channel_reason
        );
        // The kernel applies DE and 5 GHz is closed: 2.4 GHz, channel 6.
        let closed = plan(&config(""), &idle, &radio("DE", "n")).unwrap();
        assert_eq!((closed.band, closed.channel), (Band::TwoPointFourGhz, 6));
        // Nothing names a country: US, said to be a guess.
        let mut unknown = radio("00", "n");
        unknown.time_zone = None;
        let guess = plan(&config(""), &idle, &unknown).unwrap().country.unwrap();
        assert!(guess.is_guess());
        assert!(
            country_text(&guess).ends_with("no system time zone is set; wifi.country sets it"),
            "{}",
            country_text(&guess)
        );
        // No channel open at all: CarPlay's own network cannot run there.
        let mut dead = radio("US", "d");
        dead.channels[0].1 = Ok(vec![channel(5180, "r"), channel(2437, "d")]);
        let err = plan(&config(""), &idle, &dead).unwrap_err();
        assert!(
            err.to_string()
                .starts_with("wlan0 cannot run CarPlay's network: no channel is open"),
            "{err}"
        );
        // Channels that cannot be read: channel 36, saying so.
        let mut no_channels = radios();
        no_channels.channels.clear();
        let unread = plan(&config(""), &idle, &no_channels).unwrap();
        assert_eq!(unread.channel, 36);
        assert!(unread.channel_reason.contains("could not be read"));
    }

    #[test]
    fn configured_country_and_channel_override() {
        let idle = [wifi("wlan0", None)];
        let set = plan_for("[wifi]\ncountry = \"FR\"\nchannel = 44", &idle);
        assert_eq!((set.band, set.channel), (Band::FiveGhz, 44));
        assert_eq!(set.channel_reason, "set by wifi.channel = 44");
        assert_eq!(country_text(&set.country.unwrap()), "FR (wifi.country)");
        let two = plan_for("[wifi]\nband_2ghz = true", &idle);
        assert_eq!((two.band, two.channel), (Band::TwoPointFourGhz, 6));
        assert_eq!(two.channel_reason, "set by wifi.band_2ghz");
        // Even where the radio's flags would close it: the kernel decides at start.
        let forced = plan(&config("[wifi]\nchannel = 36"), &idle, &radio("US", "n")).unwrap();
        assert_eq!(forced.channel, 36);
    }

    #[test]
    fn auto_uses_an_idle_interface_directly() {
        let plan = plan_for("", &[wifi("wlan0", None)]);
        assert_eq!(plan.interface, "wlan0");
        assert_eq!(plan.parent, None);
        assert_eq!((plan.band, plan.channel), (Band::FiveGhz, 36));
        // With two radios, the idle one is used and the connected one is left alone.
        let plan = plan_for("", &[wifi("wlan0", Some(5180)), wifi("wlan1", None)]);
        assert_eq!((plan.interface.as_str(), plan.parent), ("wlan1", None));
    }

    fn plan_for(text: &str, interfaces: &[WifiInterface]) -> Plan {
        plan(&config(text), interfaces, &radios()).unwrap()
    }

    #[test]
    fn modes_can_be_forced() {
        let connected = [wifi("wlan0", Some(2437))];
        let dedicated = plan_for("[wifi]\nmode = \"dedicated\"", &connected);
        assert_eq!(
            (dedicated.interface.as_str(), dedicated.channel),
            ("wlan0", 36)
        );
        assert!(dedicated.summary.contains("leaves"));
        let beside = plan_for("[wifi]\nmode = \"virtual\"", &connected);
        assert_eq!(beside.interface, "carplay0");
        assert_eq!((beside.band, beside.channel), (Band::TwoPointFourGhz, 6));
        assert!(beside.summary.contains("2.4 GHz"));
        let idle = plan_for(
            "[wifi]\nmode = \"virtual\"\nchannel = 44",
            &[wifi("wlan0", None)],
        );
        assert_eq!((idle.interface.as_str(), idle.channel), ("carplay0", 44));
        assert_eq!(idle.parent.as_deref(), Some("wlan0"));
    }

    /// After a restart beside the host's connection the network stays beside it, also while
    /// the host is not connected; an adapter that came back under another name is found
    /// again instead of failing every start until the receiver restarts.
    #[test]
    fn restarts_stay_beside_the_hosts_adapter_under_any_name() {
        let auto = config("");
        let replanned = |beside, interfaces: &[WifiInterface]| {
            replan(&auto, beside, interfaces, &radios()).unwrap()
        };
        // Disconnected: beside it anyway, not taking it over as auto would.
        let idle = replanned(Some("wlan0"), &[wifi("wlan0", None)]);
        assert_eq!(
            (idle.interface.as_str(), idle.parent.as_deref()),
            ("carplay0", Some("wlan0"))
        );
        assert_eq!(plan_for("", &[wifi("wlan0", None)]).parent, None);
        // Unplugged and plugged into another port.
        let renamed = replanned(Some("wlan0"), &[wifi("wlx0011", Some(5745))]);
        assert_eq!(
            (renamed.interface.as_str(), renamed.parent.as_deref()),
            ("carplay0", Some("wlx0011"))
        );
        // Still there beside another connected one: the same one.
        let kept = replanned(
            Some("wlan1"),
            &[wifi("wlan0", Some(5180)), wifi("wlan1", Some(5745))],
        );
        assert_eq!(kept.parent.as_deref(), Some("wlan1"));
        // An interface named in the configuration stays the one to use.
        let named = config("[wifi]\ninterface = \"wlan0\"");
        let err = replan(
            &named,
            Some("wlan0"),
            &[wifi("wlx0011", Some(5745))],
            &radios(),
        )
        .unwrap_err();
        assert!(err.to_string().contains("wifi.interface wlan0"), "{err}");
    }

    #[test]
    fn unusable_channels_are_explained() {
        let err = plan(&config(""), &[wifi("wlan0", Some(5660))], &radios()).unwrap_err();
        assert!(err.to_string().contains("radar (DFS) channel"), "{err}");
        assert!(err.to_string().contains("dedicated"), "{err}");
        let err = plan(&config(""), &[wifi("wlan0", Some(5955))], &radios()).unwrap_err();
        assert!(err.to_string().contains("5955 MHz"), "{err}");
        assert!(err.to_string().contains("6 GHz needs WPA3"), "{err}");
        // 2.4 GHz channel 14 is not 6 GHz.
        let err = plan(&config(""), &[wifi("wlan0", Some(2484))], &radios()).unwrap_err();
        assert!(
            err.to_string()
                .contains("2484 MHz, a channel CarPlay's network does not run on"),
            "{err}"
        );
        assert!(!err.to_string().contains("6 GHz"), "{err}");
        // Dedicated mode does not care about the host's channel.
        assert_eq!(
            plan_for("[wifi]\nmode = \"dedicated\"", &[wifi("wlan0", Some(5660))]).interface,
            "wlan0"
        );
    }

    /// Beside a connection the access point gets the connection's channel, so a no-IR mark
    /// on it stops the plan, counted as the channel choice counts it.
    #[test]
    fn a_no_ir_channel_rules_out_running_beside_a_connection() {
        let connected = [wifi("wlan0", Some(5745))];
        // The kernel applies US, the country chosen, and its rules mark 149 no-IR.
        let err = plan(&config(""), &connected, &radio("US", "n")).unwrap_err();
        assert!(
            err.to_string()
                .contains("on channel 149, which the radio marks no-IR under US"),
            "{err}"
        );
        assert!(err.to_string().contains("dedicated"), "{err}");
        // A radio that manages its own regulatory domain (Intel's LAR): its marks count.
        let mut lar = radio("00", "n");
        lar.domains[0].self_managed = true;
        let err = plan(&config(""), &connected, &lar).unwrap_err();
        assert!(err.to_string().contains("no-IR under DE"), "{err}");
        // The world domain's marks do not: the access point sets DE before it starts.
        let world = plan(&config(""), &connected, &radio("00", "n")).unwrap();
        assert_eq!(
            (world.channel, world.parent.as_deref()),
            (149, Some("wlan0"))
        );
        // Dedicated mode picks a channel of its own.
        let dedicated = plan(&config("[wifi]\nmode = \"dedicated\""), &connected, &lar).unwrap();
        assert_eq!(
            (dedicated.band, dedicated.channel),
            (Band::TwoPointFourGhz, 6)
        );
        assert!(
            dedicated.summary.contains("Bluetooth to be off"),
            "{}",
            dedicated.summary
        );
    }

    mod decide {
        use std::net::{IpAddr, Ipv4Addr};

        use carplay_iap2::shared_network::{HostNetwork, NetworkSecurity};

        use super::super::*;
        use super::config;

        fn own_ap() -> OwnAp {
            OwnAp {
                plan: Ok(Plan {
                    interface: "wlan0".into(),
                    parent: None,
                    band: Band::FiveGhz,
                    channel: 36,
                    channel_reason: "36 is open for an access point under US".into(),
                    country: None,
                    summary: "using wlan0".into(),
                }),
                program: Ok("hostapd (/usr/sbin/hostapd)".into()),
                radio_off: None,
                failed: None,
            }
        }

        fn wifi_host(config: &Config) -> Result<Shared> {
            Shared::choose(
                config,
                "wlan0",
                true,
                &HostNetwork {
                    ssid: Some(b"Home".to_vec()),
                    channel: Some(149),
                    security: Some(NetworkSecurity::WpaPersonal),
                    passphrase: Some("correct horse".into()),
                },
                Some(Band::FiveGhz),
                [IpAddr::V4(Ipv4Addr::new(192, 168, 1, 219))],
                &[],
            )
        }

        fn ethernet_host(config: &Config) -> Result<Shared> {
            Shared::choose(
                config,
                "enp2s0",
                false,
                &HostNetwork::default(),
                None,
                [IpAddr::V4(Ipv4Addr::new(192, 168, 1, 219))],
                &[],
            )
        }

        /// The `carplay check` finding about `blocker`.
        fn finding_id(blocker: &Blocker) -> &'static str {
            match blocker {
                Blocker::Interface(_) => "wifi",
                Blocker::Program(_) => "ap-program",
                Blocker::RadioOff(_) => "rfkill-wifi",
                Blocker::Failed(_) => "network-failed",
            }
        }

        fn not_needed() -> Result<Shared> {
            panic!("the network this computer is on was read although not needed")
        }

        #[test]
        fn the_own_network_when_this_computer_can_run_it() {
            for mode in [WifiMode::Auto, WifiMode::Dedicated, WifiMode::Virtual] {
                let choice = decide(mode, &own_ap(), not_needed).unwrap();
                assert!(matches!(choice, Choice::OwnAp(plan) if plan.interface == "wlan0"));
            }
        }

        #[test]
        fn auto_falls_back_to_the_computers_network_when_it_works() {
            let auto = config("");
            let cases = [
                (
                    OwnAp {
                        plan: Err("this computer has no Wi-Fi interface".into()),
                        ..own_ap()
                    },
                    "wifi",
                ),
                (
                    OwnAp {
                        program: Err(WifiBackend::Auto),
                        ..own_ap()
                    },
                    "ap-program",
                ),
                (
                    OwnAp {
                        radio_off: Some(RadioOff {
                            radio: "phy0".into(),
                            hard: true,
                        }),
                        ..own_ap()
                    },
                    "rfkill-wifi",
                ),
                (
                    OwnAp {
                        failed: Some("starting the access point on wlan0: hostapd exited".into()),
                        ..own_ap()
                    },
                    "network-failed",
                ),
            ];
            for (own_ap, id) in cases {
                let choice = decide(WifiMode::Auto, &own_ap, || wifi_host(&auto)).unwrap();
                let Choice::Shared { shared, fallback } = choice else {
                    panic!("{id}: not the computer's network");
                };
                assert_eq!(shared.ssid(), Some("Home"));
                assert_eq!(shared.plan().interface, "wlan0");
                let ids: Vec<&str> = fallback.iter().map(finding_id).collect();
                assert_eq!(ids, [id]);
            }
        }

        #[test]
        fn without_either_the_own_networks_reason_leads() {
            let missing = OwnAp {
                program: Err(WifiBackend::Auto),
                ..own_ap()
            };
            // Without Bluetooth nothing can ask the iPhone which network it is on.
            let no_bluetooth = config("[bluetooth]\nenabled = false");
            let err =
                decide(WifiMode::Auto, &missing, || ethernet_host(&no_bluetooth)).unwrap_err();
            let no = err.downcast_ref::<NoNetwork>().expect("NoNetwork");
            assert_eq!(no.blockers, [Blocker::Program(WifiBackend::Auto)]);
            assert_eq!(
                err.to_string(),
                "neither hostapd nor wpa_supplicant is installed, and one of them runs CarPlay's \
                 own Wi-Fi network. The network this computer is on cannot be used instead: \
                 this computer is connected by cable, not to a Wi-Fi network the iPhone can join"
            );
            // The configuration file's keys are the developer's way past it.
            let keys = config(
                "[wifi.shared]\nssid = \"Home\"\npassphrase = \"correct horse\"\n\
                 [bluetooth]\nenabled = false",
            );
            assert!(matches!(
                decide(WifiMode::Auto, &missing, || ethernet_host(&keys)),
                Ok(Choice::Shared { .. })
            ));
            // With Bluetooth the iPhone is asked instead (one prompt on it), so the fallback
            // works on Ethernet with nothing set.
            let asked = decide(WifiMode::Auto, &missing, || ethernet_host(&config(""))).unwrap();
            assert!(matches!(
                asked,
                Choice::Shared { shared, .. } if shared.ask.is_some() && shared.ssid().is_none()
            ));
        }

        #[test]
        fn forced_modes_do_not_fall_back() {
            let missing = OwnAp {
                plan: Err("wifi.interface wlan5 is not a Wi-Fi interface here".into()),
                ..own_ap()
            };
            for mode in [WifiMode::Dedicated, WifiMode::Virtual] {
                let err = decide(mode, &missing, not_needed).unwrap_err();
                assert_eq!(
                    err.to_string(),
                    "wifi.interface wlan5 is not a Wi-Fi interface here"
                );
            }
            // "shared" uses the computer's network even when the own one could run, and
            // its errors are its own.
            let shared = config("[wifi]\nmode = \"shared\"\n[bluetooth]\nenabled = false");
            let choice = decide(WifiMode::Shared, &own_ap(), || wifi_host(&shared)).unwrap();
            assert!(matches!(choice, Choice::Shared { fallback, .. } if fallback.is_empty()));
            let err = decide(WifiMode::Shared, &own_ap(), || ethernet_host(&shared)).unwrap_err();
            assert!(err.downcast_ref::<NoNetwork>().is_none());
            assert!(
                err.to_string().starts_with("shared network on enp2s0"),
                "{err}"
            );
        }

        #[test]
        fn blockers_come_most_basic_first() {
            let everything = OwnAp {
                plan: Err("no interface".into()),
                program: Err(WifiBackend::Hostapd),
                radio_off: Some(RadioOff {
                    radio: "phy0".into(),
                    hard: false,
                }),
                failed: None,
            };
            let ids: Vec<&str> = everything.blockers().iter().map(finding_id).collect();
            assert_eq!(ids, ["wifi", "ap-program", "rfkill-wifi"]);
            assert_eq!(
                Blocker::RadioOff(RadioOff {
                    radio: "phy0".into(),
                    hard: false
                })
                .to_string(),
                "Wi-Fi is turned off (phy0: rfkill or airplane mode)"
            );
            assert_eq!(own_ap().blockers(), []);
        }
    }

    #[test]
    fn interface_choice_is_checked() {
        let err = plan(
            &config("[wifi]\ninterface = \"wlan5\""),
            &[wifi("wlan0", None)],
            &radios(),
        )
        .unwrap_err();
        assert!(err.to_string().contains("found: wlan0"), "{err}");
        assert!(plan(&config(""), &[], &radios()).is_err());
        // A virtual interface left over from a crash is not a candidate.
        let err = plan(&config(""), &[wifi("carplay0", None)], &radios()).unwrap_err();
        assert!(err.to_string().contains("no Wi-Fi interface"), "{err}");
    }
}
