//! The access point's regulatory country and channel, decided from what the kernel and
//! the system report, so that neither needs configuring.
//!
//! - Country ([`choose_country`]): a configured one; else the kernel's regulatory domain
//!   (the radio's own, else the global one) when it names a country; else the country of
//!   the system time zone, from the tz database's `zone1970.tab` and `zone.tab`, when the
//!   zone lies in exactly one; else [`FALLBACK_COUNTRY`], as a guess.
//! - Channel ([`choose_channel`]): the first channel the radio can start an access point
//!   on under the regulatory rules the kernel applies (not disabled, not no-IR, no radar
//!   detection): 36, then the other 5 GHz channels without radar detection, then 2.4 GHz
//!   channel 6, 1 or 11.
//!
//! The decisions are pure functions of [`RadioFacts`], which `RadioFacts::read` (Linux)
//! fills from nl80211 and the time zone files, so they are unit-tested without hardware.
//!
//! The channel flags a radio reports follow the regulatory domain the kernel applies now.
//! The access point program sets its country before it starts, and the kernel then
//! applies that country's rules. So the flags are taken as they are only when the kernel
//! already applies the chosen country, or when the radio manages its regulatory domain
//! itself (its firmware ignores the country the program sets). Otherwise, typically the
//! world domain `00` that the kernel starts with, whose rules mark every 5 GHz channel
//! no-IR, the no-IR marks are not counted; disabled channels and radar detection still
//! are. The kernel refuses to start an access point on a channel the country's rules do
//! not open, whatever was chosen here.

use std::fmt;
use std::path::{Path, PathBuf};

use crate::ap::{Band, channel_frequency};

/// The country used when nothing names one: a guess, logged and shown as one.
pub const FALLBACK_COUNTRY: &str = "US";

/// Where tz database files are when the `/etc/localtime` link does not say.
const ZONEINFO: &str = "/usr/share/zoneinfo";

/// Channels tried, in order: 36 first (no radar detection anywhere 5 GHz is open, and the
/// first 80 MHz block), then 149 (the other block without radar detection), then the
/// rest of both blocks, then 2.4 GHz channels that do not overlap.
const PREFERRED: [(Band, u8); 12] = [
    (Band::FiveGhz, 36),
    (Band::FiveGhz, 149),
    (Band::FiveGhz, 40),
    (Band::FiveGhz, 44),
    (Band::FiveGhz, 48),
    (Band::FiveGhz, 153),
    (Band::FiveGhz, 157),
    (Band::FiveGhz, 161),
    (Band::FiveGhz, 165),
    (Band::TwoPointFourGhz, 6),
    (Band::TwoPointFourGhz, 1),
    (Band::TwoPointFourGhz, 11),
];

/// One regulatory domain the kernel reports (`NL80211_CMD_GET_REG`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RegDomain {
    /// Its code as the kernel reports it: a country (`US`), `00` for the world domain, or
    /// another non-country code (`99` built by a driver, `98` an intersection).
    pub alpha2: String,
    /// The radio (wiphy index) whose own domain this is; `None` for the global domain.
    pub wiphy: Option<u32>,
    /// The radio manages its regulatory domain itself (in firmware) and ignores the
    /// country an access point program sets.
    pub self_managed: bool,
}

/// One channel a radio lists, with the regulatory flags the kernel applies now.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RadioChannel {
    /// Center frequency, MHz.
    pub freq_mhz: u32,
    /// Not usable at all.
    pub disabled: bool,
    /// No initiating radiation: no access point may start here.
    pub no_ir: bool,
    /// Radar detection (DFS) needed before transmitting.
    pub radar: bool,
}

/// The system time zone and the countries the tz database places it in.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TimeZone {
    /// Its name, for example `Europe/Berlin`.
    pub zone: String,
    /// ISO 3166 codes; one when the zone names a country.
    pub countries: Vec<String>,
}

impl TimeZone {
    /// The country, when the zone lies in exactly one.
    pub fn country(&self) -> Option<&str> {
        match self.countries.as_slice() {
            [one] => Some(one),
            _ => None,
        }
    }
}

/// Where a [`Country`] came from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CountrySource {
    /// Set by the caller (a configuration setting).
    Configured,
    /// The kernel's regulatory domain: the radio's own (`radio`), or the global one.
    Kernel {
        /// The radio's own domain rather than the global one.
        radio: bool,
    },
    /// The system time zone (its name).
    TimeZone(String),
    /// Nothing named a country; [`FALLBACK_COUNTRY`] is a guess. Says what was found.
    Guess(String),
}

/// The access point's regulatory country.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Country {
    /// ISO 3166-1 alpha-2, upper case.
    pub code: String,
    /// Where it came from.
    pub source: CountrySource,
}

impl Country {
    /// Whether nothing named the country.
    pub fn is_guess(&self) -> bool {
        matches!(self.source, CountrySource::Guess(_))
    }
}

impl fmt::Display for Country {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let code = &self.code;
        match &self.source {
            CountrySource::Configured => write!(f, "{code} (configured)"),
            CountrySource::Kernel { radio: false } => {
                write!(f, "{code} (the kernel's regulatory domain)")
            }
            CountrySource::Kernel { radio: true } => {
                write!(f, "{code} (the radio's own regulatory domain)")
            }
            CountrySource::TimeZone(zone) => write!(f, "{code} (the time zone, {zone})"),
            CountrySource::Guess(why) => write!(f, "{code}, a guess: {why}"),
        }
    }
}

/// `alpha2` as a country code (upper case), if it names a country: two letters, not the
/// world domain (`00`), not a driver's or an intersection's code (`99`, `98`), not `ZZ`
/// (which some firmware reports for the world domain).
pub fn country_code(alpha2: &str) -> Option<String> {
    let code = alpha2.trim_end_matches('\0');
    (code.len() == 2 && code.bytes().all(|b| b.is_ascii_alphabetic()))
        .then(|| code.to_ascii_uppercase())
        .filter(|code| code != "ZZ")
}

/// The regulatory domain that governs radio `wiphy`: its own if it has one, else the
/// global one.
pub fn governing(domains: &[RegDomain], wiphy: u32) -> Option<&RegDomain> {
    domains
        .iter()
        .find(|d| d.wiphy == Some(wiphy))
        .or_else(|| domains.iter().find(|d| d.wiphy.is_none()))
}

/// Chooses the access point's country: `configured`; else the regulatory domain of radio
/// `wiphy` (its own, else the global one) when it names a country; else the country of
/// `time_zone` when it lies in exactly one; else [`FALLBACK_COUNTRY`] as a guess.
///
/// `self_set` is a country this receiver gave its access point earlier from the time zone
/// or as a guess. The kernel keeps it as the global domain until reboot, so a global domain
/// equal to it says nothing new and is passed over.
pub fn choose_country(
    configured: Option<&str>,
    domains: &[RegDomain],
    wiphy: Option<u32>,
    time_zone: Option<&TimeZone>,
    self_set: Option<&str>,
) -> Country {
    let country = |code: String, source| Country { code, source };
    if let Some(code) = configured.and_then(country_code) {
        return country(code, CountrySource::Configured);
    }
    let own = wiphy.and_then(|w| domains.iter().find(|d| d.wiphy == Some(w)));
    if let Some(code) = own.and_then(|d| country_code(&d.alpha2)) {
        return country(code, CountrySource::Kernel { radio: true });
    }
    let global = domains.iter().find(|d| d.wiphy.is_none());
    if let Some(code) = global.and_then(|d| country_code(&d.alpha2))
        && self_set.and_then(country_code).as_deref() != Some(code.as_str())
    {
        return country(code, CountrySource::Kernel { radio: false });
    }
    if let Some(tz) = time_zone
        && let Some(code) = tz.country()
    {
        return country(code.to_owned(), CountrySource::TimeZone(tz.zone.clone()));
    }
    let kernel = match own.or(global) {
        Some(d) if d.alpha2 == "00" => "the kernel's regulatory domain is 00 (world)".to_owned(),
        Some(d) => format!("the kernel's regulatory domain is {}", d.alpha2),
        None => "the kernel's regulatory domain is not known".to_owned(),
    };
    let zone = match time_zone {
        None => "no system time zone is set".to_owned(),
        Some(tz) if tz.countries.is_empty() => {
            format!("the time zone {} is in no country", tz.zone)
        }
        Some(tz) => format!(
            "the time zone {} spans several countries ({})",
            tz.zone,
            tz.countries.join(", ")
        ),
    };
    country(
        FALLBACK_COUNTRY.to_owned(),
        CountrySource::Guess(format!("{kernel}, and {zone}")),
    )
}

/// Whether the no-IR marks of a radio whose regulatory domain is `current` ([`governing`])
/// count for an access point under `country`: when the radio manages its regulatory domain
/// itself, or when the kernel already applies `country`. Otherwise they follow a domain the
/// access point replaces with `country` before it starts (see the module notes).
pub fn no_ir_marks_apply(current: Option<&RegDomain>, country: &str) -> bool {
    current.is_some_and(|d| {
        d.self_managed || country_code(&d.alpha2).is_some_and(|code| code == country)
    })
}

/// The channel chosen for the access point, and why.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChannelChoice {
    /// Band.
    pub band: Band,
    /// Channel number.
    pub channel: u8,
    /// Why this channel, for the log: the channels passed over and what closed them.
    pub reason: String,
}

/// Why a preferred channel was passed over.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Closed {
    NotListed,
    Disabled,
    Radar,
    NoIr,
}

impl Closed {
    fn words(self) -> &'static str {
        match self {
            Self::NotListed => "not supported by the radio",
            Self::Disabled => "disabled",
            Self::Radar => "marked for radar detection (DFS)",
            Self::NoIr => "marked no-IR (no access point may start there)",
        }
    }
}

/// Chooses the access point's channel on a radio with `channels`, for `country`, where
/// `current` is the regulatory domain that governs the radio now ([`governing`]): the
/// first of 36, 149, 40, 44, 48, 153, 157, 161, 165, then 2.4 GHz 6, 1, 11 that the
/// radio lists and that is not disabled, not marked for radar detection and (when the
/// flags are for `country`, see the module notes) not no-IR. `Err` says why none is open.
pub fn choose_channel(
    channels: &[RadioChannel],
    country: &str,
    current: Option<&RegDomain>,
) -> Result<ChannelChoice, String> {
    let flags_apply = no_ir_marks_apply(current, country);
    let mut closed: Vec<(Band, u8, Closed)> = Vec::new();
    for (band, number) in PREFERRED {
        let freq = channel_frequency(band, number);
        let why = match channels.iter().find(|c| c.freq_mhz == freq) {
            None => Some(Closed::NotListed),
            Some(c) if c.disabled => Some(Closed::Disabled),
            Some(c) if c.radar => Some(Closed::Radar),
            Some(c) if c.no_ir && flags_apply => Some(Closed::NoIr),
            Some(_) => None,
        };
        let Some(why) = why else {
            let mut parts = vec![describe_closed(&closed)];
            parts.retain(|p| !p.is_empty());
            parts.push(format!(
                "{number} is open for an access point under {country}"
            ));
            if !flags_apply {
                parts.push(match current {
                    Some(d) => format!(
                        "the radio's no-IR marks were not counted, since they follow the \
                         kernel's current domain {} and the access point sets {country} first",
                        d.alpha2
                    ),
                    None => "the radio's no-IR marks were not counted, since the kernel's \
                             regulatory domain is not known"
                        .to_owned(),
                });
            }
            let reason = parts.join("; ");
            return Ok(ChannelChoice {
                band,
                channel: number,
                reason,
            });
        };
        closed.push((band, number, why));
    }
    Err(format!(
        "no channel is open for an access point under {country}: {}",
        describe_closed(&closed)
    ))
}

/// "36, 40 marked no-IR (...); 149 disabled", or "no 5 GHz band" when the radio lists
/// none of the 5 GHz channels tried.
fn describe_closed(closed: &[(Band, u8, Closed)]) -> String {
    let no_5ghz = closed
        .iter()
        .filter(|(band, _, _)| *band == Band::FiveGhz)
        .count()
        == PREFERRED
            .iter()
            .filter(|(band, _)| *band == Band::FiveGhz)
            .count()
        && closed
            .iter()
            .filter(|(band, _, _)| *band == Band::FiveGhz)
            .all(|(_, _, why)| *why == Closed::NotListed);
    let mut groups: Vec<(Closed, Vec<String>)> = Vec::new();
    for &(band, number, why) in closed {
        if no_5ghz && band == Band::FiveGhz {
            continue;
        }
        match groups.iter_mut().find(|(w, _)| *w == why) {
            Some((_, numbers)) => numbers.push(number.to_string()),
            None => groups.push((why, vec![number.to_string()])),
        }
    }
    let mut parts: Vec<String> = Vec::new();
    if no_5ghz {
        parts.push("the radio has no 5 GHz band".to_owned());
    }
    parts.extend(
        groups
            .iter()
            .map(|(why, numbers)| format!("{} {}", numbers.join(", "), why.words())),
    );
    parts.join("; ")
}

/// What the kernel and the system report for choosing the country and channel.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RadioFacts {
    /// The kernel's regulatory domains: the global one and each radio's own (empty when
    /// they could not be read).
    pub domains: Vec<RegDomain>,
    /// The system time zone, if one is set.
    pub time_zone: Option<TimeZone>,
    /// Each radio's channels by wiphy index, or why they could not be read.
    pub channels: Vec<(u32, Result<Vec<RadioChannel>, String>)>,
    /// A country this receiver set itself earlier from the time zone or a guess (see
    /// [`choose_country`]).
    pub self_set: Option<String>,
}

impl RadioFacts {
    /// [`choose_country`] for radio `wiphy`.
    pub fn country(&self, configured: Option<&str>, wiphy: Option<u32>) -> Country {
        choose_country(
            configured,
            &self.domains,
            wiphy,
            self.time_zone.as_ref(),
            self.self_set.as_deref(),
        )
    }

    /// [`choose_channel`] on radio `wiphy` for `country`. When its channels could not be
    /// read: channel 36, saying so.
    pub fn channel(&self, wiphy: u32, country: &str) -> Result<ChannelChoice, String> {
        let channels = self
            .channels
            .iter()
            .find(|(w, _)| *w == wiphy)
            .map_or_else(|| Err("not read".to_owned()), |(_, c)| c.clone());
        match channels {
            Ok(channels) => choose_channel(&channels, country, governing(&self.domains, wiphy)),
            Err(err) => Ok(ChannelChoice {
                band: Band::FiveGhz,
                channel: 36,
                reason: format!(
                    "the radio's channels could not be read ({err}); 36 is the default"
                ),
            }),
        }
    }
}

#[cfg(target_os = "linux")]
impl RadioFacts {
    /// Reads the regulatory domains and the channels of radios `wiphys` (nl80211; no
    /// privileges needed), and the system time zone. Changes nothing.
    pub fn read(wiphys: impl IntoIterator<Item = u32>) -> Self {
        let mut nl = crate::nl80211::Nl80211::open();
        let domains = match nl.as_mut().map_err(|e| e.to_string()) {
            Ok(nl) => nl.regulatory_domains().map_err(|e| e.to_string()),
            Err(err) => Err(err),
        }
        .unwrap_or_else(|err| {
            tracing::debug!(error = %err, "the kernel's regulatory domains cannot be read");
            Vec::new()
        });
        let mut channels: Vec<(u32, Result<Vec<RadioChannel>, String>)> = Vec::new();
        for wiphy in wiphys {
            if channels.iter().any(|(w, _)| *w == wiphy) {
                continue;
            }
            let read = match nl.as_mut() {
                Ok(nl) => nl.wiphy_channels(wiphy).map_err(|e| e.to_string()),
                Err(err) => Err(err.to_string()),
            };
            channels.push((wiphy, read));
        }
        Self {
            domains,
            time_zone: system_time_zone(),
            channels,
            self_set: None,
        }
    }
}

/// The system time zone, from the `/etc/localtime` link (else `/etc/timezone`), and its
/// countries from the tz database ([`zone_countries`]). `None` when no zone is set.
pub fn system_time_zone() -> Option<TimeZone> {
    let link = std::fs::read_link("/etc/localtime").ok();
    let from_link = link
        .as_deref()
        .and_then(|target| zone_from_link(&target.to_string_lossy()));
    let (zone, dir) = if let Some(found) = from_link {
        found
    } else {
        let text = std::fs::read_to_string("/etc/timezone").ok()?;
        let zone = text.lines().next()?.trim();
        (valid_zone(zone).then(|| zone.to_owned())?, None)
    };
    let dirs: Vec<PathBuf> = dir.into_iter().chain([PathBuf::from(ZONEINFO)]).collect();
    let read = |name: &str| {
        dirs.iter()
            .find_map(|dir| std::fs::read_to_string(dir.join(name)).ok())
    };
    let countries = zone_countries(
        &zone,
        read("zone1970.tab").as_deref(),
        read("zone.tab").as_deref(),
        read("tzdata.zi").as_deref(),
    );
    Some(TimeZone { zone, countries })
}

/// The zone name in an `/etc/localtime` link target, and the tz database directory it
/// points into: `/usr/share/zoneinfo/Europe/Berlin` and `../usr/share/zoneinfo/posix/
/// Europe/Berlin` give `Europe/Berlin`. Relative targets are taken from `/etc`.
pub fn zone_from_link(target: &str) -> Option<(String, Option<PathBuf>)> {
    let at = target.rfind("zoneinfo/")?;
    let dir = Path::new("/etc").join(&target[..at + "zoneinfo".len()]);
    let rest = &target[at + "zoneinfo/".len()..];
    let zone = rest
        .strip_prefix("posix/")
        .or_else(|| rest.strip_prefix("right/"))
        .unwrap_or(rest);
    valid_zone(zone).then(|| (zone.to_owned(), Some(dir)))
}

/// A tz zone name: letters, digits, `/`, `_`, `-`, `+`, without `..` or a leading `/`.
fn valid_zone(zone: &str) -> bool {
    !zone.is_empty()
        && !zone.starts_with('/')
        && !zone.contains("..")
        && zone
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '/' | '_' | '-' | '+'))
}

/// The countries of time zone `zone` in the tz database: its `zone1970.tab` row when that
/// names one country, else its `zone.tab` row when that names one (`zone.tab` keeps one
/// row per country, so a zone `zone1970.tab` shares between countries, such as
/// `Europe/Berlin`, maps to the country of its city there). A name neither table lists is
/// followed as a link (`L target name` in `tzdata.zi`, for example `Europe/Kiev` to
/// `Europe/Kyiv`). Several countries when the zone spans them; none when no table has it.
pub fn zone_countries(
    zone: &str,
    zone1970: Option<&str>,
    zone_tab: Option<&str>,
    tzdata_zi: Option<&str>,
) -> Vec<String> {
    let mut name = zone.to_owned();
    // Links point at zones, so one step is enough; a few more guard against odd files.
    for _ in 0..4 {
        let wide = zone1970.map_or_else(Vec::new, |t| tab_countries(t, &name));
        let narrow = zone_tab.map_or_else(Vec::new, |t| tab_countries(t, &name));
        if wide.len() == 1 {
            return wide;
        }
        if narrow.len() == 1 {
            return narrow;
        }
        if !wide.is_empty() || !narrow.is_empty() {
            return if wide.is_empty() { narrow } else { wide };
        }
        match tzdata_zi.and_then(|zi| link_target(zi, &name)) {
            Some(target) if target != name => name = target,
            _ => break,
        }
    }
    Vec::new()
}

/// The country codes of `zone`'s rows in a `zone1970.tab` or `zone.tab` (tab-separated:
/// codes, coordinates, zone, comments; `#` starts a comment line).
fn tab_countries(text: &str, zone: &str) -> Vec<String> {
    let mut found: Vec<String> = Vec::new();
    for line in text.lines().filter(|l| !l.starts_with('#')) {
        let mut fields = line.split('\t');
        let (Some(codes), Some(_), Some(name)) = (fields.next(), fields.next(), fields.next())
        else {
            continue;
        };
        if name.trim() != zone {
            continue;
        }
        for code in codes.split(',').filter_map(country_code) {
            if !found.contains(&code) {
                found.push(code);
            }
        }
    }
    found
}

/// The zone a link `name` points at in `tzdata.zi` (`L Europe/Kyiv Europe/Kiev`).
fn link_target(tzdata_zi: &str, name: &str) -> Option<String> {
    tzdata_zi.lines().find_map(|line| {
        let mut words = line.split_whitespace();
        (words.next() == Some("L")).then_some(())?;
        let target = words.next()?;
        (words.next() == Some(name)).then(|| target.to_owned())
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    // Real rows from tzdata 2025b.
    const ZONE1970: &str = "\
# tzdb timezone descriptions
#
#country-
#codes\tcoordinates\tTZ\tcomments
AE,OM,RE,SC,TF\t+2518+05518\tAsia/Dubai\tCrozet
CH,DE,LI\t+4723+00832\tEurope/Zurich\tBüsingen
DE,DK,NO,SE,SJ\t+5230+01322\tEurope/Berlin\tmost of Germany
GB,GG,IM,JE\t+513030-0000731\tEurope/London
UA\t+5026+03031\tEurope/Kyiv\tmost of Ukraine
US\t+340308-1181434\tAmerica/Los_Angeles\tPacific
";
    const ZONE_TAB: &str = "\
# tzdb timezone descriptions (deprecated version)
#country-
#code\tcoordinates\tTZ\t\t\tcomments
AE\t+2518+05518\tAsia/Dubai
CH\t+4723+00832\tEurope/Zurich
DE\t+5230+01322\tEurope/Berlin\tmost of Germany
DK\t+5540+01235\tEurope/Copenhagen
GB\t+513030-0000731\tEurope/London
UA\t+5026+03031\tEurope/Kyiv\tmost of Ukraine
US\t+340308-1181434\tAmerica/Los_Angeles\tPacific
";
    const TZDATA_ZI: &str = "\
# version 2025b
Z Europe/Kyiv 2:2:4 - LMT 1880
L America/Los_Angeles US/Pacific
L Europe/Kyiv Europe/Kiev
L Etc/UTC UTC
";

    fn countries(zone: &str) -> Vec<String> {
        zone_countries(zone, Some(ZONE1970), Some(ZONE_TAB), Some(TZDATA_ZI))
    }

    #[test]
    fn zones_map_to_one_country_where_they_can() {
        assert_eq!(countries("America/Los_Angeles"), ["US"]);
        assert_eq!(countries("Europe/Kyiv"), ["UA"]);
        // zone1970.tab shares these between countries; zone.tab names the city's.
        assert_eq!(countries("Europe/Berlin"), ["DE"]);
        assert_eq!(countries("Europe/Zurich"), ["CH"]);
        assert_eq!(countries("Asia/Dubai"), ["AE"]);
        // Only in zone.tab.
        assert_eq!(countries("Europe/Copenhagen"), ["DK"]);
        // Old names, through tzdata.zi's links.
        assert_eq!(countries("Europe/Kiev"), ["UA"]);
        assert_eq!(countries("US/Pacific"), ["US"]);
        // No country.
        assert_eq!(countries("Etc/UTC"), Vec::<String>::new());
        assert_eq!(countries("UTC"), Vec::<String>::new());
        assert_eq!(countries("Mars/Olympus"), Vec::<String>::new());
    }

    #[test]
    fn zones_without_zone_tab_keep_every_country() {
        assert_eq!(
            zone_countries("Europe/Berlin", Some(ZONE1970), None, None),
            ["DE", "DK", "NO", "SE", "SJ"]
        );
        assert_eq!(
            zone_countries("Europe/Kyiv", None, Some(ZONE_TAB), None),
            ["UA"]
        );
        assert_eq!(
            zone_countries("Europe/Kiev", Some(ZONE1970), Some(ZONE_TAB), None),
            Vec::<String>::new()
        );
        // Malformed rows are skipped.
        assert_eq!(
            zone_countries("A/B", Some("XX A/B\nus\t+1\tA/B\n1,2\t+1\tA/B"), None, None),
            ["US"]
        );
    }

    #[test]
    fn reads_zone_names_from_localtime_links() {
        let zone = |t: &str| zone_from_link(t).map(|(z, _)| z);
        assert_eq!(
            zone_from_link("/usr/share/zoneinfo/America/Los_Angeles"),
            Some((
                "America/Los_Angeles".into(),
                Some(PathBuf::from("/usr/share/zoneinfo"))
            ))
        );
        assert_eq!(
            zone_from_link("../usr/share/zoneinfo/posix/Europe/Berlin"),
            Some((
                "Europe/Berlin".into(),
                Some(PathBuf::from("/etc/../usr/share/zoneinfo"))
            ))
        );
        // macOS.
        assert_eq!(
            zone("/var/db/timezone/zoneinfo/Europe/London").as_deref(),
            Some("Europe/London")
        );
        assert_eq!(zone("/etc/zoneinfo/UTC").as_deref(), Some("UTC"));
        assert_eq!(zone("/usr/share/zoneinfo/"), None);
        assert_eq!(zone("/usr/share/zoneinfo/../../etc/passwd"), None);
        assert_eq!(zone("/etc/localtime-copy"), None);
    }

    fn domain(alpha2: &str, wiphy: Option<u32>) -> RegDomain {
        RegDomain {
            alpha2: alpha2.into(),
            wiphy,
            self_managed: false,
        }
    }

    fn tz(zone: &str, countries: &[&str]) -> TimeZone {
        TimeZone {
            zone: zone.into(),
            countries: countries.iter().map(|c| (*c).to_owned()).collect(),
        }
    }

    #[test]
    fn country_comes_from_the_first_source_that_names_one() {
        let berlin = tz("Europe/Berlin", &["DE"]);
        let world = [domain("00", None)];
        let us = [domain("US", None)];
        // Configured wins over everything.
        let c = choose_country(Some("FR"), &us, Some(0), Some(&berlin), None);
        assert_eq!(
            (c.code.as_str(), &c.source),
            ("FR", &CountrySource::Configured)
        );
        // The kernel's global domain.
        let c = choose_country(None, &us, Some(0), Some(&berlin), None);
        assert_eq!(
            (c.code.as_str(), &c.source),
            ("US", &CountrySource::Kernel { radio: false })
        );
        assert_eq!(c.to_string(), "US (the kernel's regulatory domain)");
        // The radio's own domain wins over the global one; another radio's does not count.
        let both = [
            domain("US", None),
            domain("JP", Some(1)),
            domain("GB", Some(0)),
        ];
        let c = choose_country(None, &both, Some(1), None, None);
        assert_eq!(
            (c.code.as_str(), &c.source),
            ("JP", &CountrySource::Kernel { radio: true })
        );
        assert_eq!(choose_country(None, &both, Some(2), None, None).code, "US");
        // A radio whose own domain is the world: the global country.
        let own_world = [domain("00", Some(0)), domain("SE", None)];
        assert_eq!(
            choose_country(None, &own_world, Some(0), None, None).code,
            "SE"
        );
        // The world domain (and other non-countries): the time zone.
        for kernel in [
            &world[..],
            &[domain("99", None)],
            &[domain("ZZ", None)],
            &[],
        ] {
            let c = choose_country(None, kernel, Some(0), Some(&berlin), None);
            assert_eq!(
                (c.code.as_str(), &c.source),
                ("DE", &CountrySource::TimeZone("Europe/Berlin".into()))
            );
        }
        assert_eq!(
            choose_country(None, &world, Some(0), Some(&berlin), None).to_string(),
            "DE (the time zone, Europe/Berlin)"
        );
        // Lower case from the kernel is accepted.
        assert_eq!(
            choose_country(None, &[domain("de", None)], None, None, None).code,
            "DE"
        );
    }

    #[test]
    fn a_country_the_receiver_set_itself_is_not_the_kernels() {
        let berlin = tz("Europe/Berlin", &["DE"]);
        let us = [domain("US", None)];
        // US is in the kernel only because an earlier start guessed it: the time zone.
        let c = choose_country(None, &us, Some(0), Some(&berlin), Some("US"));
        assert_eq!(
            (c.code.as_str(), &c.source),
            ("DE", &CountrySource::TimeZone("Europe/Berlin".into()))
        );
        // Still a guess without a time zone, whatever case it was stored in.
        let c = choose_country(None, &us, Some(0), None, Some("us"));
        assert!(c.is_guess(), "{c}");
        // Another country in the kernel came from elsewhere, and so does the radio's own.
        let c = choose_country(None, &[domain("GB", None)], None, Some(&berlin), Some("US"));
        assert_eq!(c.code, "GB");
        let own = [domain("US", None), domain("US", Some(0))];
        let c = choose_country(None, &own, Some(0), Some(&berlin), Some("US"));
        assert_eq!(c.source, CountrySource::Kernel { radio: true });
        // Configured still wins.
        let c = choose_country(Some("US"), &us, Some(0), Some(&berlin), Some("US"));
        assert_eq!(c.source, CountrySource::Configured);
    }

    #[test]
    fn country_is_a_guess_when_nothing_names_one() {
        let c = choose_country(None, &[domain("00", None)], Some(0), None, None);
        assert_eq!(c.code, "US");
        assert!(c.is_guess());
        assert_eq!(
            c.to_string(),
            "US, a guess: the kernel's regulatory domain is 00 (world), and no system time \
             zone is set"
        );
        let utc = choose_country(None, &[], None, Some(&tz("Etc/UTC", &[])), None);
        assert!(utc.is_guess());
        assert!(utc.to_string().contains("not known"), "{utc}");
        assert!(
            utc.to_string().contains("Etc/UTC is in no country"),
            "{utc}"
        );
        let shared = choose_country(
            None,
            &[],
            None,
            Some(&tz("Europe/Berlin", &["DE", "DK"])),
            None,
        );
        assert!(
            shared
                .to_string()
                .contains("spans several countries (DE, DK)"),
            "{shared}"
        );
    }

    /// A channel table like `iw phy` shows: freq, then the flags.
    fn table(rows: &[(u32, &str)]) -> Vec<RadioChannel> {
        rows.iter()
            .map(|&(freq_mhz, flags)| RadioChannel {
                freq_mhz,
                disabled: flags.contains('d'),
                no_ir: flags.contains('n'),
                radar: flags.contains('r'),
            })
            .collect()
    }

    /// The MT7902 under US: 2.4 GHz 1 to 11, 12 to 14 disabled; 5 GHz 36 to 48 open, 52
    /// to 144 radar, 149 to 165 open, 169 to 177 no-IR.
    fn mt7902_us() -> Vec<RadioChannel> {
        let mut rows: Vec<(u32, &str)> = (1..=11).map(|ch| (2407 + 5 * ch, "")).collect();
        rows.extend([(2467, "d"), (2472, "d"), (2484, "d")]);
        rows.extend([36, 40, 44, 48].map(|ch| (5000 + 5 * ch, "")));
        rows.extend(
            [
                52, 56, 60, 64, 100, 104, 108, 112, 116, 120, 124, 128, 132, 136, 140, 144,
            ]
            .map(|ch| (5000 + 5 * ch, "r")),
        );
        rows.extend([149, 153, 157, 161, 165].map(|ch| (5000 + 5 * ch, "")));
        rows.extend([169, 173, 177].map(|ch| (5000 + 5 * ch, "n")));
        table(&rows)
    }

    fn pick(channels: &[RadioChannel], country: &str, current: &RegDomain) -> (Band, u8) {
        let choice = choose_channel(channels, country, Some(current)).unwrap();
        (choice.band, choice.channel)
    }

    #[test]
    fn channel_36_when_open() {
        let us = domain("US", None);
        let choice = choose_channel(&mt7902_us(), "US", Some(&us)).unwrap();
        assert_eq!((choice.band, choice.channel), (Band::FiveGhz, 36));
        assert_eq!(choice.reason, "36 is open for an access point under US");
    }

    #[test]
    fn other_5ghz_channels_before_2ghz() {
        let us = domain("US", None);
        // 36 to 48 no-IR (for example a driver's own rules): 149.
        let mut channels = mt7902_us();
        for c in channels
            .iter_mut()
            .filter(|c| (5180..=5240).contains(&c.freq_mhz))
        {
            c.no_ir = true;
        }
        let choice = choose_channel(&channels, "US", Some(&us)).unwrap();
        assert_eq!((choice.band, choice.channel), (Band::FiveGhz, 149));
        assert_eq!(
            choice.reason,
            "36 marked no-IR (no access point may start there); 149 is open for an access \
             point under US"
        );
        // 36 disabled alone: 149 still comes before 40.
        let mut channels = mt7902_us();
        channels[14].disabled = true;
        assert_eq!(pick(&channels, "US", &us), (Band::FiveGhz, 149));
        // Only 44 open on 5 GHz.
        let channels = table(&[
            (5180, "n"),
            (5200, "r"),
            (5220, ""),
            (5745, "d"),
            (2437, ""),
        ]);
        assert_eq!(pick(&channels, "US", &us), (Band::FiveGhz, 44));
    }

    #[test]
    fn falls_back_to_2ghz() {
        let us = domain("US", None);
        // No 5 GHz band at all.
        let two: Vec<RadioChannel> = mt7902_us()
            .into_iter()
            .filter(|c| c.freq_mhz < 3000)
            .collect();
        let choice = choose_channel(&two, "US", Some(&us)).unwrap();
        assert_eq!((choice.band, choice.channel), (Band::TwoPointFourGhz, 6));
        assert_eq!(
            choice.reason,
            "the radio has no 5 GHz band; 6 is open for an access point under US"
        );
        // A 5 GHz band where nothing may start an access point (Intel's firmware rules).
        let mut lar = mt7902_us();
        for c in lar.iter_mut().filter(|c| c.freq_mhz > 5000) {
            c.no_ir = true;
        }
        let self_managed = RegDomain {
            self_managed: true,
            ..domain("00", Some(0))
        };
        let choice = choose_channel(&lar, "DE", Some(&self_managed)).unwrap();
        assert_eq!((choice.band, choice.channel), (Band::TwoPointFourGhz, 6));
        assert!(
            choice.reason.starts_with(
                "36, 149, 40, 44, 48, 153, 157, 161, 165 marked no-IR (no access point may \
                 start there); 6 is open"
            ),
            "{}",
            choice.reason
        );
        // 6 closed: 1, then 11.
        let channels = table(&[(2437, "n"), (2412, "d"), (2462, "")]);
        assert_eq!(pick(&channels, "US", &us), (Band::TwoPointFourGhz, 11));
        let channels = table(&[(2437, "d"), (2412, "")]);
        assert_eq!(pick(&channels, "US", &us), (Band::TwoPointFourGhz, 1));
    }

    #[test]
    fn nothing_open_is_an_error() {
        let us = domain("US", None);
        let channels = table(&[(5180, "r"), (2437, "d"), (2412, "d"), (2462, "d")]);
        let err = choose_channel(&channels, "US", Some(&us)).unwrap_err();
        assert_eq!(
            err,
            "no channel is open for an access point under US: 36 marked for radar detection \
             (DFS); 149, 40, 44, 48, 153, 157, 161, 165 not supported by the radio; 6, 1, 11 \
             disabled"
        );
        assert!(choose_channel(&[], "US", Some(&us)).is_err());
    }

    #[test]
    fn no_ir_counts_only_when_the_flags_are_for_the_country() {
        // The world domain marks all of 5 GHz no-IR; the access point sets DE first.
        let mut world = mt7902_us();
        for c in world.iter_mut().filter(|c| c.freq_mhz > 5000) {
            c.no_ir = true;
        }
        let choice = choose_channel(&world, "DE", Some(&domain("00", None))).unwrap();
        assert_eq!((choice.band, choice.channel), (Band::FiveGhz, 36));
        assert!(
            choice.reason.ends_with(
                "follow the kernel's current domain 00 and the access point sets DE first"
            ),
            "{}",
            choice.reason
        );
        // Unknown domain: the same.
        let choice = choose_channel(&world, "DE", None).unwrap();
        assert_eq!(choice.channel, 36);
        assert!(choice.reason.contains("not known"), "{}", choice.reason);
        // The kernel already applies DE: no-IR counts.
        assert_eq!(
            pick(&world, "DE", &domain("DE", None)),
            (Band::TwoPointFourGhz, 6)
        );
        // Disabled and radar count whatever the domain.
        let channels = table(&[(5180, "r"), (5745, "d"), (5200, "n")]);
        assert_eq!(
            pick(&channels, "DE", &domain("00", None)),
            (Band::FiveGhz, 40)
        );
    }

    #[test]
    fn no_ir_marks_apply_for_the_kernels_country_or_a_self_managed_radio() {
        assert!(no_ir_marks_apply(Some(&domain("DE", None)), "DE"));
        assert!(no_ir_marks_apply(Some(&domain("de", Some(0))), "DE"));
        assert!(!no_ir_marks_apply(Some(&domain("US", None)), "DE"));
        assert!(!no_ir_marks_apply(Some(&domain("00", None)), "DE"));
        assert!(!no_ir_marks_apply(None, "DE"));
        let self_managed = RegDomain {
            self_managed: true,
            ..domain("00", Some(0))
        };
        assert!(no_ir_marks_apply(Some(&self_managed), "DE"));
    }

    #[test]
    fn facts_pick_the_radio_and_default_without_its_channels() {
        let facts = RadioFacts {
            domains: vec![domain("US", None)],
            time_zone: Some(tz("Europe/Berlin", &["DE"])),
            channels: vec![(0, Ok(mt7902_us())), (1, Err("no reply".into()))],
            self_set: None,
        };
        let country = facts.country(None, Some(0));
        assert_eq!(country.code, "US");
        let choice = facts.channel(0, &country.code).unwrap();
        assert_eq!(choice.channel, 36);
        let unread = facts.channel(1, "US").unwrap();
        assert_eq!((unread.band, unread.channel), (Band::FiveGhz, 36));
        assert_eq!(
            unread.reason,
            "the radio's channels could not be read (no reply); 36 is the default"
        );
        assert!(facts.channel(7, "US").unwrap().reason.contains("not read"));
        assert_eq!(facts.country(Some("NL"), Some(0)).code, "NL");
    }

    #[test]
    fn country_codes() {
        assert_eq!(country_code("US\0").as_deref(), Some("US"));
        assert_eq!(country_code("gb").as_deref(), Some("GB"));
        for not in ["00", "99", "98", "ZZ", "U", "USA", "U1", ""] {
            assert_eq!(country_code(not), None, "{not}");
        }
    }
}
