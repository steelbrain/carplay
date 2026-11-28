//! Shared-network mode on Android (TVs by default): the iPhone is sent to the home network
//! this device is on, Wi-Fi or Ethernet, instead of a network of the app's own. The app
//! reads what Android shows of that network ([`SharedRequest`]) and asks Rust, before the
//! receiver starts, which network to hand the iPhone or why it cannot
//! ([`select`], the `Native.sharedNetwork` JNI call); the rules are the portable ones in
//! [`carplay_iap2::shared_network`], shared with the Linux receiver.
//!
//! When Android shows neither the network's name nor its password and the user has typed
//! neither, the iPhone is asked for its own network over iAP2 (0x5700,
//! [`DeviceWifiRequest`]); iOS asks its user first. If it declines or stays silent, the app
//! asks the user for the password, with Skip trying without it.

use std::net::IpAddr;

use carplay_iap2::accessory::{DeviceWifiOutcome, DeviceWifiRequest, WifiSecurity};
use carplay_iap2::shared_network::{
    HostNetwork, NetworkSecurity, Origin, SharedNetwork, SharedNetworkError, SharedSettings,
    start_session_addresses,
};
use serde::Deserialize;
use serde_json::{Value, json};

/// What the app sees of the network it is on, and the two settings.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct SharedRequest {
    /// The SSID this device's Wi-Fi is on, when Android shows it (it needs location
    /// access); `None` on Ethernet.
    #[serde(default)]
    pub host_ssid: Option<String>,
    /// The channel of that Wi-Fi connection (2.4 or 5 GHz); `None` on Ethernet, 6 GHz or
    /// when unknown.
    #[serde(default)]
    pub host_channel: Option<u8>,
    /// `WifiInfo.getCurrentSecurityType()` (Android 12+), `-1` or absent when unknown.
    #[serde(default)]
    pub host_security: Option<i32>,
    /// The network name the user set (empty: none).
    #[serde(default)]
    pub ssid: Option<String>,
    /// The password the user set (empty: none).
    #[serde(default)]
    pub passphrase: Option<String>,
    /// The user chose to try without the password.
    #[serde(default)]
    pub passphrase_skipped: bool,
    /// `Wi-Fi` or `Ethernet`: how this device is on the network.
    #[serde(default)]
    pub transport: Option<String>,
    /// The addresses of the interface on the network.
    #[serde(default)]
    pub addresses: Vec<IpAddr>,
}

impl SharedRequest {
    /// What Android shows of the network (never its password).
    pub fn host(&self) -> HostNetwork {
        HostNetwork {
            ssid: non_empty(self.host_ssid.as_deref()).map(String::into_bytes),
            channel: self.host_channel.filter(|c| *c > 0),
            security: self.host_security.and_then(NetworkSecurity::from_android),
            passphrase: None,
        }
    }

    /// What the user set.
    pub fn settings(&self) -> SharedSettings {
        SharedSettings {
            ssid: non_empty(self.ssid.as_deref()),
            passphrase: non_empty(self.passphrase.as_deref()),
            // Skip: the iPhone gets the SSID with an empty passphrase.
            allow_unknown_passphrase: self.passphrase_skipped,
        }
    }

    /// Asking the iPhone for its network, with what is known here to fall back on.
    pub fn device_wifi_request(&self) -> DeviceWifiRequest {
        DeviceWifiRequest::new(self.host(), self.settings())
    }
}

fn non_empty(s: Option<&str>) -> Option<String> {
    s.filter(|s| !s.is_empty()).map(str::to_owned)
}

/// The network to hand the iPhone, as JSON for the app: `ssid`, `passphrase` (empty when
/// the user skipped it), `channel`, `security` (`wpa2Personal` or `wpa3Transition`, as
/// [`crate::config::NetworkConfig`] takes it), `ssidFrom` and `passphraseFrom` (`host`,
/// `settings` or `unknown`), the 0x4301 `addresses` and `askPhone: false`.
///
/// When the name or the password is missing (and not skipped), `askPhone: true` with what
/// is known (`ssid` empty when the name is not); the receiver then asks the iPhone.
///
/// Or `error`, in words for the user: the network cannot be used whatever the iPhone says
/// (open, WEP, WPA3 only, Enterprise), or this device has no IPv4 address on it.
pub fn select(request: &SharedRequest) -> Value {
    let addresses = start_session_addresses(request.addresses.iter().copied());
    if !addresses.iter().any(IpAddr::is_ipv4) {
        return json!({
            "error": "This device has no IPv4 address on the network yet",
        });
    }
    let host = request.host();
    let settings = request.settings();
    let (network, ask_phone) = match SharedNetwork::select(&host, &settings) {
        Ok(network) => (Some(network), false),
        // The iPhone may know the name; nothing more can be checked without it.
        Err(SharedNetworkError::NoSsid) => (None, true),
        // Only the password is missing: the iPhone may know it. What the network itself
        // rules out still applies.
        Err(SharedNetworkError::NoPassphrase(_)) => {
            let lenient = SharedSettings {
                allow_unknown_passphrase: true,
                ..settings
            };
            match SharedNetwork::select(&host, &lenient) {
                Ok(network) => (Some(network), true),
                Err(err) => return json!({ "error": capitalize(&err.to_string()) }),
            }
        }
        Err(err) => return json!({ "error": capitalize(&err.to_string()) }),
    };
    let Some(network) = network else {
        return json!({
            "askPhone": true,
            "ssid": "",
            "passphrase": "",
            "channel": 0,
            "security": "wpa2Personal",
            "addresses": addresses,
        });
    };
    json!({
        "askPhone": ask_phone,
        "ssid": network.ssid,
        "passphrase": network.passphrase,
        "channel": network.channel,
        "security": security(network.security),
        "ssidFrom": origin(network.ssid_origin),
        "passphraseFrom": origin(network.passphrase_origin),
        "addresses": addresses,
    })
}

fn security(security: WifiSecurity) -> &'static str {
    match security {
        WifiSecurity::Wpa3Transition => "wpa3Transition",
        _ => "wpa2Personal",
    }
}

/// `host`, `settings`, `unknown` or `device`, for the app.
pub fn origin(origin: Origin) -> &'static str {
    match origin {
        Origin::Host => "host",
        Origin::Settings => "settings",
        Origin::Unknown => "unknown",
        Origin::Device => "device",
    }
}

/// What came of asking the iPhone for its network, for the app: `answered`, `declined`,
/// `unavailable` or `timedOut`; the SSID it named; why that network is not used, if it is
/// not.
pub fn device_outcome(
    outcome: &DeviceWifiOutcome,
) -> (&'static str, Option<String>, Option<String>) {
    match outcome {
        DeviceWifiOutcome::Answered { ssid, problem } => (
            "answered",
            Some(ssid.clone()),
            problem.as_ref().map(|p| capitalize(&p.to_string())),
        ),
        DeviceWifiOutcome::Declined => ("declined", None, None),
        DeviceWifiOutcome::Unavailable => ("unavailable", None, None),
        DeviceWifiOutcome::TimedOut => ("timedOut", None, None),
    }
}

/// The portable messages start in lower case, to follow other text; the app shows them on
/// their own.
pub(crate) fn capitalize(text: &str) -> String {
    let mut chars = text.chars();
    chars.next().map_or_else(String::new, |first| {
        first.to_uppercase().chain(chars).collect()
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn request() -> SharedRequest {
        SharedRequest {
            host_ssid: Some("Home".into()),
            host_channel: Some(36),
            host_security: Some(2),
            ssid: None,
            passphrase: Some("correct horse".into()),
            passphrase_skipped: false,
            transport: Some("Wi-Fi".into()),
            addresses: vec![
                "fe80::1".parse().unwrap(),
                "2001:db8::5".parse().unwrap(),
                "192.168.1.20".parse().unwrap(),
            ],
        }
    }

    #[test]
    fn wpa2_home_network_from_wifi() {
        let out = select(&request());
        assert_eq!(out["askPhone"], false);
        assert_eq!(out["ssid"], "Home");
        assert_eq!(out["ssidFrom"], "host");
        assert_eq!(out["channel"], 36);
        assert_eq!(out["security"], "wpa2Personal");
        assert_eq!(out["passphrase"], "correct horse");
        // IPv4 first, link-local IPv6 next, the global one left out.
        assert_eq!(out["addresses"], json!(["192.168.1.20", "fe80::1"]));
    }

    #[test]
    fn ethernet_without_a_name_asks_the_phone() {
        let mut ethernet = request();
        ethernet.transport = Some("Ethernet".into());
        ethernet.host_ssid = None;
        ethernet.host_channel = None;
        ethernet.host_security = None;
        let out = select(&ethernet);
        assert_eq!(out["askPhone"], true);
        assert_eq!(out["ssid"], "");
        assert_eq!(out["channel"], 0);
        ethernet.ssid = Some("Home".into());
        let out = select(&ethernet);
        assert_eq!(out["askPhone"], false);
        assert_eq!(out["ssidFrom"], "settings");
        assert_eq!(out["channel"], 0);
    }

    #[test]
    fn open_and_enterprise_networks_are_refused() {
        let mut open = request();
        open.host_security = Some(0);
        let error = select(&open)["error"].as_str().unwrap().to_owned();
        assert!(error.contains("open network"), "{error}");
        // Without a password too: the iPhone is not asked about a network that cannot work.
        open.passphrase = None;
        let error = select(&open)["error"].as_str().unwrap().to_owned();
        assert!(error.contains("open network"), "{error}");
        let mut enterprise = request();
        enterprise.host_security = Some(3);
        assert!(
            select(&enterprise)["error"]
                .as_str()
                .unwrap()
                .contains("Enterprise")
        );
        // SAE may be a transition network: allowed, as WPA2.
        let mut sae = request();
        sae.host_security = Some(4);
        assert_eq!(select(&sae)["security"], "wpa2Personal");
    }

    #[test]
    fn a_hidden_wifi_name_asks_the_phone() {
        let mut hidden = request();
        hidden.host_ssid = None;
        let out = select(&hidden);
        assert_eq!(out["askPhone"], true);
        assert_eq!(out["ssid"], "");
    }

    #[test]
    fn a_missing_password_asks_the_phone_and_skip_does_not() {
        let mut unknown = request();
        unknown.passphrase = Some(String::new());
        let out = select(&unknown);
        assert_eq!(out["askPhone"], true);
        assert_eq!(out["ssid"], "Home");
        assert_eq!(out["passphrase"], "");
        unknown.passphrase_skipped = true;
        let out = select(&unknown);
        assert_eq!(out["askPhone"], false);
        assert_eq!(out["passphrase"], "");
        assert_eq!(out["passphraseFrom"], "unknown");
        // A typed password wins over Skip.
        unknown.passphrase = Some("correct horse".into());
        assert_eq!(select(&unknown)["passphraseFrom"], "settings");
    }

    #[test]
    fn missing_ipv4_is_explained() {
        let mut no_ipv4 = request();
        no_ipv4.addresses.retain(IpAddr::is_ipv6);
        assert!(
            select(&no_ipv4)["error"]
                .as_str()
                .unwrap()
                .contains("no IPv4")
        );
    }

    #[test]
    fn the_phone_request_carries_what_is_known() {
        let mut hidden = request();
        hidden.host_ssid = None;
        hidden.passphrase = None;
        let ask = hidden.device_wifi_request();
        assert_eq!(ask.host.ssid, None);
        assert_eq!(ask.host.channel, Some(36));
        assert_eq!(ask.host.security, Some(NetworkSecurity::WpaPersonal));
        assert_eq!(ask.settings, SharedSettings::default());
        assert_eq!(ask.wait, carplay_iap2::accessory::DEVICE_WIFI_WAIT);
    }

    #[test]
    fn phone_outcomes_have_names() {
        assert_eq!(
            device_outcome(&DeviceWifiOutcome::Declined),
            ("declined", None, None)
        );
        assert_eq!(device_outcome(&DeviceWifiOutcome::TimedOut).0, "timedOut");
        let (name, ssid, problem) = device_outcome(&DeviceWifiOutcome::Answered {
            ssid: "Cafe".into(),
            problem: Some(SharedNetworkError::Open("Cafe".into())),
        });
        assert_eq!((name, ssid.as_deref()), ("answered", Some("Cafe")));
        assert!(problem.unwrap().starts_with("\"Cafe\" is an open network"));
    }
}
