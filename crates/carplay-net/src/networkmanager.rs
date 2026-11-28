//! What NetworkManager knows about the connection on an interface, read over D-Bus: its
//! name and type, a Wi-Fi network's SSID and key management, and the saved passphrase.
//!
//! Every call here only reads. The passphrase comes from
//! `Settings.Connection.GetSecrets("802-11-wireless-security")`, which returns secrets "from
//! persistent storage or a Secret Agent running in the requestor's session": as root that
//! covers system-owned secrets (the default for connections made with `nmcli` or saved for
//! all users), but not secrets a desktop keeps in the user's keyring, which then come back
//! as `None`.

use std::collections::HashMap;
use std::fmt;
use std::time::Duration;

use dbus::arg::{PropMap, prop_cast};
use dbus::blocking::Connection;
use dbus::blocking::stdintf::org_freedesktop_dbus::Properties as _;

use crate::{Error, Result, iface};

/// NetworkManager's bus name.
const NM: &str = "org.freedesktop.NetworkManager";
/// Its root object.
const NM_PATH: &str = "/org/freedesktop/NetworkManager";
/// Interface of a device object.
const DEVICE: &str = "org.freedesktop.NetworkManager.Device";
/// Interface of an active connection object.
const ACTIVE: &str = "org.freedesktop.NetworkManager.Connection.Active";
/// Interface of a saved connection (settings) object.
const SETTINGS_CONNECTION: &str = "org.freedesktop.NetworkManager.Settings.Connection";
/// The Wi-Fi security setting, and the setting name `GetSecrets` takes.
const WIRELESS_SECURITY: &str = "802-11-wireless-security";
/// Connection type of a Wi-Fi connection.
pub const WIRELESS: &str = "802-11-wireless";
/// How long each D-Bus call may take.
const TIMEOUT: Duration = Duration::from_secs(2);

/// D-Bus errors that mean "NetworkManager has nothing for this interface" rather than a
/// failure: NetworkManager is not running, or the device is unknown to it.
const NOT_THERE: &[&str] = &[
    "org.freedesktop.DBus.Error.ServiceUnknown",
    "org.freedesktop.DBus.Error.NameHasNoOwner",
    "org.freedesktop.NetworkManager.UnknownDevice",
];

/// The connection NetworkManager has active on an interface.
///
/// `Debug` output leaves the passphrase out.
#[derive(Clone, PartialEq, Eq)]
pub struct NmConnection {
    /// The connection's name (`connection.id`), e.g. "Home" or "Wired connection 1".
    pub id: String,
    /// Its type (`connection.type`): [`WIRELESS`], `802-3-ethernet`, `bridge`, ...
    pub kind: String,
    /// For Wi-Fi, the SSID (`802-11-wireless.ssid`).
    pub ssid: Option<Vec<u8>>,
    /// For Wi-Fi, `802-11-wireless-security.key-mgmt` (`wpa-psk`, `sae`, `wpa-eap`, `owe`,
    /// `none` for WEP, ...). `None` when the connection has no security setting: an open
    /// network.
    pub key_mgmt: Option<String>,
    /// For Wi-Fi, the saved passphrase (`802-11-wireless-security.psk`), when
    /// NetworkManager hands it to this process.
    pub psk: Option<String>,
}

impl fmt::Debug for NmConnection {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("NmConnection")
            .field("id", &self.id)
            .field("kind", &self.kind)
            .field("ssid", &self.ssid.as_deref().map(String::from_utf8_lossy))
            .field("key_mgmt", &self.key_mgmt)
            .field("psk", &self.psk.as_ref().map(|_| "<redacted>"))
            .finish()
    }
}

/// The connection NetworkManager has active on `interface`. `Ok(None)` when there is no
/// system bus, NetworkManager is not running, it does not know the interface, or the
/// interface has no active connection. A passphrase NetworkManager does not hand out (a
/// keyring secret, or no permission) leaves [`NmConnection::psk`] `None`; it is not an error.
pub fn active_connection(interface: &str) -> Result<Option<NmConnection>> {
    iface::validate_name(interface)?;
    let bus = match Connection::new_system() {
        Ok(bus) => bus,
        Err(err) => {
            tracing::debug!(%err, "no D-Bus system bus; not asking NetworkManager");
            return Ok(None);
        }
    };
    let nm = bus.with_proxy(NM, NM_PATH, TIMEOUT);
    let device: (dbus::Path<'static>,) =
        match nm.method_call(NM, "GetDeviceByIpIface", (interface,)) {
            Ok(device) => device,
            Err(err) if err.name().is_some_and(|name| NOT_THERE.contains(&name)) => {
                tracing::debug!(interface, %err, "NetworkManager does not manage the interface");
                return Ok(None);
            }
            Err(err) => return Err(dbus_error("GetDeviceByIpIface", &err)),
        };
    let active: dbus::Path<'static> = bus
        .with_proxy(NM, device.0, TIMEOUT)
        .get(DEVICE, "ActiveConnection")
        .map_err(|e| dbus_error("reading the device's active connection", &e))?;
    if &*active == "/" {
        return Ok(None);
    }
    let settings_path: dbus::Path<'static> = bus
        .with_proxy(NM, active, TIMEOUT)
        .get(ACTIVE, "Connection")
        .map_err(|e| dbus_error("reading the active connection's settings path", &e))?;
    let saved = bus.with_proxy(NM, settings_path, TIMEOUT);
    let (settings,): (HashMap<String, PropMap>,) = saved
        .method_call(SETTINGS_CONNECTION, "GetSettings", ())
        .map_err(|e| dbus_error("GetSettings", &e))?;
    let mut connection = from_settings(&settings);
    if connection.kind == WIRELESS && settings.contains_key(WIRELESS_SECURITY) {
        let secrets: std::result::Result<(HashMap<String, PropMap>,), _> =
            saved.method_call(SETTINGS_CONNECTION, "GetSecrets", (WIRELESS_SECURITY,));
        match secrets {
            Ok((secrets,)) => {
                connection.psk = psk_from_secrets(&secrets);
                if connection.psk.is_none() {
                    tracing::debug!(
                        id = connection.id,
                        "NetworkManager returned no passphrase (kept by a user's secret agent?)"
                    );
                }
            }
            Err(err) => {
                tracing::debug!(id = connection.id, %err, "NetworkManager did not hand out the passphrase");
            }
        }
    }
    Ok(Some(connection))
}

fn dbus_error(what: &str, err: &dbus::Error) -> Error {
    Error::NetworkManager(format!("{what}: {err}"))
}

/// The connection described by a `GetSettings` reply (without the passphrase).
fn from_settings(settings: &HashMap<String, PropMap>) -> NmConnection {
    let text = |setting: &str, key: &str| {
        settings
            .get(setting)
            .and_then(|map| prop_cast::<String>(map, key))
            .cloned()
    };
    NmConnection {
        id: text("connection", "id").unwrap_or_default(),
        kind: text("connection", "type").unwrap_or_default(),
        ssid: settings
            .get(WIRELESS)
            .and_then(|map| prop_cast::<Vec<u8>>(map, "ssid"))
            .cloned(),
        key_mgmt: text(WIRELESS_SECURITY, "key-mgmt"),
        psk: None,
    }
}

/// The passphrase in a `GetSecrets("802-11-wireless-security")` reply.
fn psk_from_secrets(secrets: &HashMap<String, PropMap>) -> Option<String> {
    secrets
        .get(WIRELESS_SECURITY)
        .and_then(|map| prop_cast::<String>(map, "psk"))
        .filter(|psk| !psk.is_empty())
        .cloned()
}

#[cfg(test)]
mod tests {
    use dbus::arg::{RefArg, Variant};

    use super::*;

    fn setting(entries: Vec<(&str, Box<dyn RefArg>)>) -> PropMap {
        entries
            .into_iter()
            .map(|(k, v)| (k.to_owned(), Variant(v)))
            .collect()
    }

    fn wifi_settings(key_mgmt: Option<&str>) -> HashMap<String, PropMap> {
        let mut settings = HashMap::new();
        settings.insert(
            "connection".to_owned(),
            setting(vec![
                ("id", Box::new("Home".to_owned())),
                ("type", Box::new(WIRELESS.to_owned())),
                ("uuid", Box::new("0a1b".to_owned())),
            ]),
        );
        settings.insert(
            WIRELESS.to_owned(),
            setting(vec![
                ("ssid", Box::new(b"Home".to_vec())),
                ("mode", Box::new("infrastructure".to_owned())),
            ]),
        );
        if let Some(key_mgmt) = key_mgmt {
            settings.insert(
                WIRELESS_SECURITY.to_owned(),
                setting(vec![
                    ("key-mgmt", Box::new(key_mgmt.to_owned())),
                    ("psk-flags", Box::new(0u32)),
                ]),
            );
        }
        settings
    }

    #[test]
    fn reads_a_wifi_connection() {
        let connection = from_settings(&wifi_settings(Some("wpa-psk")));
        assert_eq!(
            connection,
            NmConnection {
                id: "Home".into(),
                kind: WIRELESS.into(),
                ssid: Some(b"Home".to_vec()),
                key_mgmt: Some("wpa-psk".into()),
                psk: None,
            }
        );
        // An open network has no security setting.
        assert_eq!(from_settings(&wifi_settings(None)).key_mgmt, None);
    }

    #[test]
    fn reads_a_wired_connection() {
        let mut settings = HashMap::new();
        settings.insert(
            "connection".to_owned(),
            setting(vec![
                ("id", Box::new("Wired connection 1".to_owned())),
                ("type", Box::new("802-3-ethernet".to_owned())),
            ]),
        );
        let connection = from_settings(&settings);
        assert_eq!(connection.kind, "802-3-ethernet");
        assert_eq!((connection.ssid, connection.key_mgmt), (None, None));
    }

    #[test]
    fn reads_the_passphrase_from_secrets() {
        let mut secrets = HashMap::new();
        secrets.insert(
            WIRELESS_SECURITY.to_owned(),
            setting(vec![("psk", Box::new("correct horse".to_owned()))]),
        );
        assert_eq!(psk_from_secrets(&secrets).as_deref(), Some("correct horse"));
        // A keyring-owned secret comes back without `psk`, or empty.
        secrets.insert(WIRELESS_SECURITY.to_owned(), setting(vec![]));
        assert_eq!(psk_from_secrets(&secrets), None);
        secrets.insert(
            WIRELESS_SECURITY.to_owned(),
            setting(vec![("psk", Box::new(String::new()))]),
        );
        assert_eq!(psk_from_secrets(&secrets), None);
        assert_eq!(psk_from_secrets(&HashMap::new()), None);
    }

    #[test]
    fn debug_hides_the_passphrase() {
        let connection = NmConnection {
            psk: Some("correct horse".into()),
            ..from_settings(&wifi_settings(Some("wpa-psk")))
        };
        let text = format!("{connection:?}");
        assert!(!text.contains("correct horse"), "{text}");
        assert!(text.contains("<redacted>"), "{text}");
    }

    /// Prints what the host reports for `CARPLAY_NM_INTERFACES` (comma-separated, default
    /// `wlan0`): the default route's interface, then per interface whether it is Ethernet,
    /// its associated access point, and NetworkManager's connection (passphrase redacted).
    /// Read only. Run with `--ignored --nocapture`.
    #[test]
    #[ignore = "reads the host's network"]
    fn live_host_network() {
        println!("default route: {:?}", iface::default_route_interface());
        let names = std::env::var("CARPLAY_NM_INTERFACES").unwrap_or_else(|_| "wlan0".into());
        for name in names.split(',') {
            println!("{name}: ethernet {}", iface::is_ethernet(name));
            match crate::wifi::associated_bss(name) {
                Ok(bss) => println!(
                    "{name}: associated {:?}",
                    bss.map(|b| (b.bssid, b.freq_mhz, b.capability, b.ies.len()))
                ),
                Err(err) => println!("{name}: associated: {err}"),
            }
            println!("{name}: NetworkManager {:?}", active_connection(name));
        }
    }
}
