//! Adapter selection, power, Class of Device, and saving/restoring adapter properties.

use std::path::Path;
use std::time::Duration;

use bluer::{Adapter, Address, ErrorKind, InternalErrorKind, Session};

use crate::class::ClassOfDevice;
use crate::{AdapterRestore, Error, btmgmt, format_address, rfkill};

/// Opens the configured adapter, or BlueZ's default one (`hci0` if present, otherwise the
/// first in name order).
pub(super) async fn open(session: &Session, wanted: Option<&str>) -> Result<Adapter, Error> {
    let mut names = session
        .adapter_names()
        .await
        .map_err(|e| map_err("list Bluetooth adapters", e))?;
    names.sort();
    let name = match wanted {
        Some(wanted) if names.iter().any(|n| n == wanted) => wanted.to_owned(),
        Some(_) | None if names.is_empty() => return Err(Error::NoAdapter),
        Some(wanted) => {
            return Err(Error::AdapterNotFound {
                name: wanted.to_owned(),
                available: names.join(", "),
            });
        }
        None if names.iter().any(|n| n == "hci0") => "hci0".to_owned(),
        None => names.swap_remove(0),
    };
    session
        .adapter(&name)
        .map_err(|e| map_err("open the Bluetooth adapter", e))
}

/// Powers the adapter on, turning an rfkill block into [`Error::RfkillBlocked`].
pub(super) async fn power_on(adapter: &Adapter) -> Result<(), Error> {
    let rfkill_error = || {
        rfkill::adapter_state(Path::new(rfkill::SYSFS_RFKILL), adapter.name())
            .filter(|s| s.is_blocked())
            .map(|s| Error::RfkillBlocked {
                adapter: adapter.name().to_owned(),
                soft: s.soft,
                hard: s.hard,
            })
    };
    if let Some(e) = rfkill_error() {
        return Err(e);
    }
    tracing::info!(adapter = adapter.name(), "powering on Bluetooth adapter");
    match adapter.set_powered(true).await {
        Ok(()) => Ok(()),
        Err(e) => Err(rfkill_error().unwrap_or_else(|| map_err("power on the adapter", e))),
    }
}

/// Sets the class to Car Audio unless `before`, the class read just before, already is.
/// The caller records `before` to put back first. Never fails: problems are logged.
pub(super) async fn set_car_audio_class(adapter: &Adapter, before: ClassOfDevice) {
    if before.is_car_audio() {
        tracing::debug!(class = %before, "Class of Device is already Car Audio");
        return;
    }
    let Some(index) = btmgmt::controller_index(adapter.name()) else {
        tracing::warn!(
            adapter = adapter.name(),
            "adapter name is not hciN; leaving the Class of Device unchanged"
        );
        return;
    };
    match btmgmt::set_class(index, ClassOfDevice::CAR_AUDIO).await {
        btmgmt::Outcome::Set => {}
        btmgmt::Outcome::NotInstalled => {
            tracing::warn!(
                "btmgmt not found; Class of Device left at {before}. Install BlueZ's tools \
                 (`bluez-utils` on Arch, `bluez` on Debian) to advertise as Car Audio"
            );
            return;
        }
        btmgmt::Outcome::NotPermitted => {
            tracing::warn!(
                "not permitted to set the Class of Device (needs CAP_NET_ADMIN, which \
                 `carplay setup` grants); left at {before}"
            );
            return;
        }
        btmgmt::Outcome::Busy => {
            tracing::warn!("controller stayed busy; Class of Device left at {before}");
            return;
        }
        btmgmt::Outcome::Failed(msg) => {
            tracing::warn!("btmgmt could not set the Class of Device ({msg}); left at {before}");
            return;
        }
    }
    // bluetoothd updates Adapter1.Class when the kernel reports the change.
    for _ in 0..20 {
        if let Ok(raw) = adapter.class().await {
            let now = ClassOfDevice::from_raw(raw);
            if now.is_car_audio() {
                tracing::info!(from = %before, to = %now, "Class of Device set to Car Audio");
                return;
            }
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    tracing::warn!("btmgmt reported success but Adapter1.Class did not change to Car Audio");
}

/// Adapter properties as they were before `start`.
pub(super) struct Saved {
    pub(super) powered: bool,
    /// Effective alias (equal to `name` when no alias was set).
    pub(super) alias: String,
    pub(super) name: String,
    pub(super) pairable: bool,
    pub(super) pairable_timeout: u32,
    pub(super) discoverable: bool,
    pub(super) discoverable_timeout: u32,
}

impl Saved {
    pub(super) async fn read(adapter: &Adapter) -> Result<Self, Error> {
        let read = |e| map_err("read adapter properties", e);
        Ok(Self {
            powered: adapter.is_powered().await.map_err(read)?,
            alias: adapter.alias().await.map_err(read)?,
            name: adapter.system_name().await.map_err(read)?,
            pairable: adapter.is_pairable().await.map_err(read)?,
            pairable_timeout: adapter.pairable_timeout().await.map_err(read)?,
            discoverable: adapter.is_discoverable().await.map_err(read)?,
            discoverable_timeout: adapter.discoverable_timeout().await.map_err(read)?,
        })
    }

    /// The alias value that puts the current one back: `""` (reset to the system name)
    /// when no alias was set.
    pub(super) fn alias_to_restore(&self) -> String {
        if self.alias == self.name {
            String::new()
        } else {
            self.alias.clone()
        }
    }
}

/// The current Class of Device, if BlueZ reports it (a failure is logged).
pub(super) async fn read_class(adapter: &Adapter) -> Option<ClassOfDevice> {
    match adapter.class().await {
        Ok(raw) => Some(ClassOfDevice::from_raw(raw)),
        Err(e) => {
            tracing::warn!(error = %e, "cannot read the Class of Device; leaving it unchanged");
            None
        }
    }
}

/// Makes the adapter pairable and discoverable with `timeout` seconds. Both timeouts are
/// always written, so BlueZ restarts both timers even if they already had this value.
pub(super) async fn open_window(adapter: &Adapter, timeout: u32) -> Result<(), Error> {
    adapter
        .set_pairable_timeout(timeout)
        .await
        .map_err(|e| map_err("set the pairable timeout", e))?;
    adapter
        .set_pairable(true)
        .await
        .map_err(|e| map_err("set pairable", e))?;
    adapter
        .set_discoverable_timeout(timeout)
        .await
        .map_err(|e| map_err("set the discoverable timeout", e))?;
    adapter
        .set_discoverable(true)
        .await
        .map_err(|e| map_err("set discoverable", e))
}

/// Restarts BlueZ's discoverable and pairable timers at `timeout` seconds, turning either
/// back on if it already ran out.
///
/// Setting `PairableTimeout` restarts bluetoothd's pairable timer. Setting
/// `DiscoverableTimeout` while discoverable makes bluetoothd send the kernel a new Set
/// Discoverable with that timeout, which restarts the kernel's timer. Neither is turned
/// off on the way, so a pairing in progress is not disturbed.
pub(super) async fn rearm(adapter: &Adapter, timeout: u32) -> Result<(), Error> {
    adapter
        .set_pairable_timeout(timeout)
        .await
        .map_err(|e| map_err("set the pairable timeout", e))?;
    if !adapter.is_pairable().await.unwrap_or(false) {
        adapter
            .set_pairable(true)
            .await
            .map_err(|e| map_err("set pairable", e))?;
    }
    adapter
        .set_discoverable_timeout(timeout)
        .await
        .map_err(|e| map_err("set the discoverable timeout", e))?;
    if !adapter.is_discoverable().await.unwrap_or(false) {
        adapter
            .set_discoverable(true)
            .await
            .map_err(|e| map_err("set discoverable", e))?;
    }
    Ok(())
}

/// Marks `peer` trusted, so BlueZ authorizes its connections without asking an agent.
/// Returns whether it changed anything.
pub(super) async fn trust(adapter: &Adapter, peer: [u8; 6]) -> bluer::Result<bool> {
    let device = adapter.device(Address(peer))?;
    if device.is_trusted().await? {
        return Ok(false);
    }
    device.set_trusted(true).await?;
    tracing::info!(peer = %format_address(peer), "marked the phone trusted");
    Ok(true)
}

/// What `start` or a pairing window changed, each with the value to put back.
#[derive(Debug, Default)]
pub(super) struct Restore {
    /// Power the adapter off again.
    pub(super) power_off: bool,
    /// Alias to set (`""` resets it to the system name).
    pub(super) alias: Option<String>,
    /// Pairable flag and pairable timeout.
    pub(super) pairable: Option<(bool, u32)>,
    /// Discoverable flag and discoverable timeout.
    pub(super) discoverable: Option<(bool, u32)>,
    /// Class of Device.
    pub(super) class: Option<ClassOfDevice>,
    /// For a pairing window: what it set. Each setting is put back only while it still has
    /// that value, so a change made by hand in between wins.
    pub(super) guard: Option<Guard>,
}

/// The values a pairing window sets.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Guard {
    pub(super) alias: String,
    /// The window's length: the discoverable and pairable timeout is this or one more
    /// (opening and renewing alternate, so that BlueZ always sees a new value).
    pub(super) timeout: u32,
}

impl Guard {
    fn timeout_is_ours(&self, timeout: u32) -> bool {
        timeout == self.timeout || timeout == self.timeout.saturating_add(1)
    }
}

impl Restore {
    /// The settings part, for the caller to store while a pairing window is open.
    pub(super) fn to_public(&self, adapter: &str, address: [u8; 6]) -> AdapterRestore {
        AdapterRestore {
            adapter: adapter.to_owned(),
            address: Some(address),
            alias: self.alias.clone(),
            pairable: self.pairable,
            discoverable: self.discoverable,
            class: self.class.map(ClassOfDevice::raw),
            window_alias: self.guard.as_ref().map(|g| g.alias.clone()),
            window_timeout: self.guard.as_ref().map(|g| g.timeout),
        }
    }

    /// Settings stored by an earlier run.
    pub(super) fn from_public(stored: &AdapterRestore) -> Self {
        Self {
            power_off: false,
            alias: stored.alias.clone(),
            pairable: stored.pairable,
            discoverable: stored.discoverable,
            class: stored.class.map(ClassOfDevice::from_raw),
            guard: match (&stored.window_alias, stored.window_timeout) {
                (Some(alias), Some(timeout)) => Some(Guard {
                    alias: alias.clone(),
                    timeout,
                }),
                _ => None,
            },
        }
    }

    /// Keeps the values already recorded here (they are older, so closer to the original)
    /// and takes the rest from `newer`, including its guard.
    pub(super) fn merged_with(&self, newer: Self) -> Self {
        Self {
            power_off: self.power_off || newer.power_off,
            alias: self.alias.clone().or(newer.alias),
            pairable: self.pairable.or(newer.pairable),
            discoverable: self.discoverable.or(newer.discoverable),
            class: self.class.or(newer.class),
            guard: newer.guard.or_else(|| self.guard.clone()),
        }
    }

    /// Puts back everything recorded (with a guard, only settings that still have the
    /// window's value). Attempts every step; returns the first error. A guarded setting whose
    /// current value cannot be read counts as not put back, so it stays pending for a retry.
    pub(super) async fn apply(&self, adapter: &Adapter) -> Result<(), Error> {
        let mut first_err: Option<Error> = None;
        let mut note = |op: &'static str, r: bluer::Result<()>| {
            if let Err(e) = r {
                tracing::warn!(error = %e, "could not {op}");
                first_err.get_or_insert(map_err(op, e));
            }
        };
        let guard = self.guard.as_ref();
        let mut class_failed = false;
        if let Some((discoverable, timeout)) = self.discoverable {
            let ours = match guard {
                Some(g) => adapter
                    .discoverable_timeout()
                    .await
                    .map(|t| g.timeout_is_ours(t)),
                None => Ok(true),
            };
            match ours {
                Ok(true) => {
                    note(
                        "restore the discoverable timeout",
                        adapter.set_discoverable_timeout(timeout).await,
                    );
                    note(
                        "restore discoverable",
                        adapter.set_discoverable(discoverable).await,
                    );
                }
                Ok(false) => {
                    tracing::info!("discoverable settings changed since the pairing window; kept");
                }
                Err(e) => note("read the discoverable timeout", Err(e)),
            }
        }
        if let Some((pairable, timeout)) = self.pairable {
            let ours = match guard {
                Some(g) => adapter
                    .pairable_timeout()
                    .await
                    .map(|t| g.timeout_is_ours(t)),
                None => Ok(true),
            };
            match ours {
                Ok(true) => {
                    note(
                        "restore the pairable timeout",
                        adapter.set_pairable_timeout(timeout).await,
                    );
                    note("restore pairable", adapter.set_pairable(pairable).await);
                }
                Ok(false) => {
                    tracing::info!("pairable settings changed since the pairing window; kept");
                }
                Err(e) => note("read the pairable timeout", Err(e)),
            }
        }
        if let Some(alias) = &self.alias {
            let ours = match guard {
                Some(g) => adapter.alias().await.map(|a| a == g.alias),
                None => Ok(true),
            };
            match ours {
                Ok(true) => note(
                    "restore the adapter alias",
                    adapter.set_alias(alias.clone()).await,
                ),
                Ok(false) => tracing::info!("adapter alias changed since the pairing window; kept"),
                Err(e) => note("read the adapter alias", Err(e)),
            }
        }
        if let Some(class) = self.class {
            let ours = match guard {
                Some(_) => adapter
                    .class()
                    .await
                    .map(|raw| ClassOfDevice::from_raw(raw).is_car_audio()),
                None => Ok(true),
            };
            match ours {
                Ok(true) => class_failed = !restore_class(adapter, class).await,
                Ok(false) => {}
                Err(e) => note("read the Class of Device", Err(e)),
            }
        }
        if self.power_off {
            note(
                "power the adapter back off",
                adapter.set_powered(false).await,
            );
        }
        if class_failed {
            first_err.get_or_insert(Error::Bluez {
                operation: "restore the Class of Device",
                source: "btmgmt did not finish; see the log".into(),
            });
        }
        first_err.map_or(Ok(()), Err)
    }
}

/// Puts the class back with `btmgmt`. Returns `false` only for failures worth retrying
/// later (busy controller, timeout); a missing tool or permission is final.
async fn restore_class(adapter: &Adapter, class: ClassOfDevice) -> bool {
    let Some(index) = btmgmt::controller_index(adapter.name()) else {
        return true;
    };
    match btmgmt::set_class(index, class).await {
        btmgmt::Outcome::Set => {
            tracing::debug!(class = %class, "Class of Device restored");
            true
        }
        other @ (btmgmt::Outcome::NotInstalled | btmgmt::Outcome::NotPermitted) => {
            tracing::warn!(class = %class, result = ?other, "could not restore the Class of Device");
            true
        }
        other => {
            tracing::warn!(class = %class, result = ?other, "could not restore the Class of Device");
            false
        }
    }
}

/// D-Bus error name for "no owner for the destination name".
const DBUS_SERVICE_UNKNOWN: &str = "org.freedesktop.DBus.Error.ServiceUnknown";
const DBUS_NAME_HAS_NO_OWNER: &str = "org.freedesktop.DBus.Error.NameHasNoOwner";
const DBUS_ACCESS_DENIED: &str = "org.freedesktop.DBus.Error.AccessDenied";

/// Maps a BlueZ/D-Bus error to an actionable [`Error`].
pub(super) fn map_err(operation: &'static str, err: bluer::Error) -> Error {
    if let ErrorKind::Internal(InternalErrorKind::DBus(name)) = &err.kind {
        match name.as_str() {
            DBUS_SERVICE_UNKNOWN | DBUS_NAME_HAS_NO_OWNER => return Error::DaemonNotRunning,
            DBUS_ACCESS_DENIED => {
                return Error::PermissionDenied {
                    operation,
                    message: err.message,
                };
            }
            _ => {}
        }
    }
    Error::Bluez {
        operation,
        source: Box::new(err),
    }
}

/// Whether `err` is BlueZ's `org.bluez.Error.<name>`, including names bluer has no
/// [`ErrorKind`] for.
pub(super) fn is_bluez_error(err: &bluer::Error, name: &str) -> bool {
    match &err.kind {
        ErrorKind::Internal(InternalErrorKind::DBus(full)) => full
            .strip_prefix("org.bluez.Error.")
            .is_some_and(|n| n == name),
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn both_alternating_timeouts_are_the_windows() {
        let guard = Guard {
            alias: "CarPlay".to_owned(),
            timeout: 180,
        };
        assert!(guard.timeout_is_ours(180));
        assert!(guard.timeout_is_ours(181));
        assert!(!guard.timeout_is_ours(0));
        assert!(!guard.timeout_is_ours(182));
    }

    #[test]
    fn merge_keeps_the_older_originals() {
        let older = Restore {
            alias: Some(String::new()),
            pairable: Some((true, 0)),
            ..Restore::default()
        };
        let newer = Restore {
            alias: Some("CarPlay".to_owned()),
            pairable: Some((false, 180)),
            discoverable: Some((false, 180)),
            guard: Some(Guard {
                alias: "CarPlay".to_owned(),
                timeout: 180,
            }),
            ..Restore::default()
        };
        let merged = older.merged_with(newer);
        assert_eq!(merged.alias.as_deref(), Some(""));
        assert_eq!(merged.pairable, Some((true, 0)));
        assert_eq!(merged.discoverable, Some((false, 180)));
        assert_eq!(merged.guard.map(|g| g.timeout), Some(180));
    }

    #[test]
    fn stored_form_round_trips() {
        let restore = Restore {
            power_off: false,
            alias: Some(String::new()),
            pairable: Some((true, 0)),
            discoverable: Some((false, 180)),
            class: Some(ClassOfDevice::from_raw(0x7c_0104)),
            guard: Some(Guard {
                alias: "CarPlay".to_owned(),
                timeout: 180,
            }),
        };
        let stored = restore.to_public("hci0", [1, 2, 3, 4, 5, 6]);
        assert!(stored.applies_to("hci0", [1, 2, 3, 4, 5, 6]));
        assert!(!stored.applies_to("hci0", [9, 9, 9, 9, 9, 9]));
        assert!(!stored.applies_to("hci1", [1, 2, 3, 4, 5, 6]));
        let back = Restore::from_public(&stored);
        assert_eq!(back.alias, restore.alias);
        assert_eq!(back.pairable, restore.pairable);
        assert_eq!(back.discoverable, restore.discoverable);
        assert_eq!(back.class, restore.class);
        assert_eq!(back.guard, restore.guard);
    }
}
