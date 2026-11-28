//! Crate-wide error type.

use std::io;

/// Errors returned by this crate's runtime APIs.
///
/// Messages for environment problems (privileges, rfkill, missing binaries, busy
/// interfaces) say what to do about them.
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum Error {
    /// A configuration value is invalid.
    #[error("invalid configuration: {0}")]
    InvalidConfig(String),

    /// The process lacks a privilege it needs.
    #[error("insufficient privileges: {0}")]
    PermissionDenied(String),

    /// The named network interface does not exist.
    #[error("network interface `{name}` not found{hint}")]
    InterfaceNotFound {
        /// Interface name that was requested.
        name: String,
        /// Extra guidance, such as the wireless interfaces that do exist.
        hint: String,
    },

    /// The interface is not an 802.11 (nl80211) interface.
    #[error("network interface `{0}` is not a Wi-Fi interface (no /sys/class/net/{0}/phy80211)")]
    NotWireless(String),

    /// The Wi-Fi hardware or driver cannot run an access point.
    #[error(
        "Wi-Fi interface `{interface}` ({phy}) does not support AP mode; \
         `iw phy {phy} info` lists the supported interface modes"
    )]
    ApModeUnsupported {
        /// Interface name.
        interface: String,
        /// Wiphy name, for example `phy0`.
        phy: String,
    },

    /// No program to run the access point (hostapd or wpa_supplicant) was found, or the
    /// configured one is not executable.
    #[error("access point program not found: {0}")]
    ApProgramNotFound(String),

    /// The hardware or the situation does not allow what was asked, for example an access
    /// point beside a Wi-Fi connection on a radio that cannot do both.
    #[error("not supported: {0}")]
    Unsupported(String),

    /// The radio is blocked by rfkill.
    #[error("{}", rfkill_message(.interface, *.hard))]
    RfkillBlocked {
        /// Interface name.
        interface: String,
        /// `true` for a hardware block (switch or firmware setting), `false` for a soft block.
        hard: bool,
    },

    /// Something else already uses the interface.
    #[error("interface busy: {0}")]
    InterfaceBusy(String),

    /// The requested address or subnet conflicts with another interface.
    #[error("address conflict: {0}")]
    AddressConflict(String),

    /// The access point program (hostapd or wpa_supplicant) failed to start or reported an
    /// error. The message names the program and includes its last output lines.
    #[error("{0}")]
    ApProgram(String),

    /// An external command failed.
    #[error("`{command}` failed: {detail}")]
    Command {
        /// The command line that was run.
        command: String,
        /// Exit status and output.
        detail: String,
    },

    /// An operation did not finish in time.
    #[error("timed out: {0}")]
    Timeout(String),

    /// An mDNS operation failed.
    #[error("mDNS: {0}")]
    Mdns(String),

    /// Asking NetworkManager over D-Bus failed.
    #[error("NetworkManager: {0}")]
    NetworkManager(String),

    /// An I/O or system call failed.
    #[error("{context}: {source}")]
    Io {
        /// What was being done.
        context: String,
        /// The underlying error.
        #[source]
        source: io::Error,
    },
}

/// Result alias using this crate's [`Error`].
pub type Result<T, E = Error> = std::result::Result<T, E>;

#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
impl Error {
    /// Wraps an I/O error with a description of what was being done.
    pub(crate) fn io(context: impl Into<String>, source: io::Error) -> Self {
        Self::Io {
            context: context.into(),
            source,
        }
    }
}

fn rfkill_message(interface: &str, hard: bool) -> String {
    if hard {
        format!(
            "Wi-Fi interface `{interface}` is hard-blocked by rfkill (hardware switch or \
             firmware setting); it cannot be unblocked in software"
        )
    } else {
        format!(
            "Wi-Fi interface `{interface}` is soft-blocked by rfkill; unblock it with \
             `rfkill unblock wlan`"
        )
    }
}

/// Adds context to `std::io::Result` values.
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
pub(crate) trait IoContext<T> {
    /// Converts the error into [`Error::Io`] with the context produced by `f`.
    fn with_context<C: Into<String>>(self, f: impl FnOnce() -> C) -> Result<T>;
}

impl<T> IoContext<T> for io::Result<T> {
    fn with_context<C: Into<String>>(self, f: impl FnOnce() -> C) -> Result<T> {
        self.map_err(|e| Error::io(f(), e))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rfkill_messages_are_actionable() {
        let soft = Error::RfkillBlocked {
            interface: "wlan0".into(),
            hard: false,
        };
        assert!(soft.to_string().contains("rfkill unblock wlan"));
        let hard = Error::RfkillBlocked {
            interface: "wlan0".into(),
            hard: true,
        };
        assert!(hard.to_string().contains("hard-blocked"));
    }
}
