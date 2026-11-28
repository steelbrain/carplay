//! Configuration for `Bluetooth::start`.

use crate::Error;

/// Longest adapter alias BlueZ can publish, in bytes (the HCI local name field).
pub const MAX_ALIAS_LEN: usize = 248;

/// Default adapter alias (the name the iPhone shows).
pub const DEFAULT_ALIAS: &str = "CarPlay";

/// How the Bluetooth adapter is set up while the receiver runs.
///
/// Everything set here is put back the way it was by `Bluetooth::shutdown`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BluetoothConfig {
    /// Adapter name such as `hci0`. `None` uses BlueZ's default adapter: `hci0` if present,
    /// otherwise the first adapter in name order.
    pub adapter: Option<String>,
    /// Name the adapter shows to other devices (BlueZ `Adapter1.Alias`) while a pairing
    /// window is open (`Bluetooth::open_pairing_window`). The rest of the time the adapter
    /// keeps the host's own alias, class, discoverable and pairable state.
    pub alias: String,
    /// Settings left behind by a pairing window that was open when the process died. They
    /// are put back first, before anything is read, if they name the adapter being opened.
    pub repair: Option<AdapterRestore>,
}

impl Default for BluetoothConfig {
    fn default() -> Self {
        Self {
            adapter: None,
            alias: DEFAULT_ALIAS.to_owned(),
            repair: None,
        }
    }
}

/// What a pairing window changes on the adapter, with the value each setting had before.
///
/// `Bluetooth::open_pairing_window` hands it over before it changes anything, and
/// `Bluetooth::pending_restore` returns it for as long as some of it has not been put back.
/// Store it meanwhile; if the process dies, pass it back as [`BluetoothConfig::repair`] at
/// the next start. BlueZ ends discoverability and pairability by itself when the window's
/// timeouts run out, but it keeps the alias (in its settings file) and the kernel keeps the
/// class.
///
/// A setting is put back only while it still has the value the window gave it
/// (`window_alias`, `window_timeout`, Car Audio), so a change made by hand in between wins.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct AdapterRestore {
    /// The adapter it applies to, such as `hci0`.
    pub adapter: String,
    /// The adapter's address, most significant byte first. When set, it must match too
    /// (adapter names follow plug order).
    pub address: Option<[u8; 6]>,
    /// Alias to set; empty resets it to the system name.
    pub alias: Option<String>,
    /// Pairable flag and pairable timeout in seconds (0: none).
    pub pairable: Option<(bool, u32)>,
    /// Discoverable flag and discoverable timeout in seconds (0: none).
    pub discoverable: Option<(bool, u32)>,
    /// Class of Device, the raw 24-bit value.
    pub class: Option<u32>,
    /// The alias the window set.
    pub window_alias: Option<String>,
    /// The discoverable and pairable timeout the window set, in seconds (renewals alternate
    /// between this and one more).
    pub window_timeout: Option<u32>,
}

impl AdapterRestore {
    /// Whether it was recorded for the adapter called `name` with `address`.
    pub fn applies_to(&self, name: &str, address: [u8; 6]) -> bool {
        self.adapter == name && self.address.is_none_or(|a| a == address)
    }

    /// Whether there is nothing to put back.
    pub fn is_empty(&self) -> bool {
        self.alias.is_none()
            && self.pairable.is_none()
            && self.discoverable.is_none()
            && self.class.is_none()
    }
}

impl BluetoothConfig {
    /// Checks the alias without touching the system.
    ///
    /// # Errors
    ///
    /// [`Error::InvalidAlias`] if the alias is empty, longer than [`MAX_ALIAS_LEN`] bytes,
    /// or contains control characters.
    pub fn validate(&self) -> Result<(), Error> {
        let reason = if self.alias.is_empty() {
            Some("it is empty")
        } else if self.alias.len() > MAX_ALIAS_LEN {
            Some("it is longer than 248 bytes")
        } else if self.alias.chars().any(char::is_control) {
            Some("it contains control characters")
        } else {
            None
        };
        if let Some(reason) = reason {
            return Err(Error::InvalidAlias {
                alias: self.alias.clone(),
                reason,
            });
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_is_valid() {
        BluetoothConfig::default().validate().unwrap();
    }

    #[test]
    fn rejects_bad_alias() {
        for alias in [String::new(), "a\tb".to_owned(), "x".repeat(249)] {
            let cfg = BluetoothConfig {
                alias,
                ..BluetoothConfig::default()
            };
            assert!(matches!(cfg.validate(), Err(Error::InvalidAlias { .. })));
        }
        let cfg = BluetoothConfig {
            alias: "é".repeat(124),
            ..BluetoothConfig::default()
        };
        cfg.validate().unwrap();
    }
}
