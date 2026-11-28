//! Error type.

/// Boxed source error from a lower layer (BlueZ via D-Bus).
pub type BoxError = Box<dyn std::error::Error + Send + Sync + 'static>;

/// Errors from setting up or tearing down the Bluetooth side of the receiver.
///
/// The messages say what to do about the problem; print them with `{}` (or `{:#}` with
/// `anyhow` to include the source chain).
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum Error {
    /// The D-Bus system bus could not be reached.
    #[error(
        "cannot connect to the D-Bus system bus; BlueZ is only reachable over it. \
         Check that the system bus daemon is running (`systemctl status dbus`) and that \
         /run/dbus/system_bus_socket is reachable from this process (containers need it \
         mounted)"
    )]
    SystemBus {
        /// Underlying D-Bus error.
        #[source]
        source: BoxError,
    },

    /// bluetoothd is not running: nothing owns `org.bluez` on the system bus.
    #[error(
        "bluetoothd is not running (nothing owns org.bluez on the system bus). Install BlueZ \
         and start it with `sudo systemctl enable --now bluetooth`"
    )]
    DaemonNotRunning,

    /// The D-Bus policy for `org.bluez` refused a call.
    #[error(
        "BlueZ refused access while trying to {operation}: {message}. Allow this user in \
         the D-Bus policy for org.bluez \
         (/usr/share/dbus-1/system.d/bluetooth.conf; if it grants access to a group such \
         as `bluetooth`, add the user to that group and log in again)"
    )]
    PermissionDenied {
        /// What the crate was doing.
        operation: &'static str,
        /// Message from the bus or BlueZ.
        message: String,
    },

    /// BlueZ knows no Bluetooth adapter.
    #[error(
        "no Bluetooth adapter found. Check `bluetoothctl list`, `rfkill list bluetooth`, and \
         the kernel log (`journalctl -k | grep -i bluetooth`) for driver or firmware errors"
    )]
    NoAdapter,

    /// The configured adapter does not exist.
    #[error("Bluetooth adapter `{name}` not found (available: {available})")]
    AdapterNotFound {
        /// The configured adapter name.
        name: String,
        /// Adapters BlueZ knows, comma separated.
        available: String,
    },

    /// The adapter is blocked by rfkill, so it cannot be powered on.
    #[error("Bluetooth adapter `{adapter}` is blocked by rfkill: {}", rfkill_hint(*.hard))]
    RfkillBlocked {
        /// Adapter name.
        adapter: String,
        /// Blocked in software.
        soft: bool,
        /// Blocked by a hardware switch or firmware setting.
        hard: bool,
    },

    /// The channel passed to the record builder is not 1..=30.
    #[error("invalid RFCOMM channel {0}: must be between 1 and 30")]
    InvalidChannel(u8),

    /// The SDP service name cannot be used.
    #[error("invalid SDP service name {name:?}: {reason}")]
    InvalidServiceName {
        /// The rejected name.
        name: String,
        /// Why it was rejected.
        reason: &'static str,
    },

    /// The adapter alias cannot be used.
    #[error("invalid adapter alias {alias:?}: {reason}")]
    InvalidAlias {
        /// The rejected alias.
        alias: String,
        /// Why it was rejected.
        reason: &'static str,
    },

    /// Every RFCOMM channel on the adapter has a listener.
    #[error("no free RFCOMM channel on adapter `{adapter}`")]
    NoFreeChannel {
        /// Adapter name.
        adapter: String,
    },

    /// Another process already registered the iAP2 profile UUID with BlueZ.
    #[error(
        "the iAP2 profile is already registered with BlueZ, most likely by another running \
         instance of this receiver; stop it first"
    )]
    ProfileAlreadyRegistered,

    /// BlueZ has no record of the device.
    #[error(
        "Bluetooth device {peer} is not known to BlueZ; it has to pair with this adapter first"
    )]
    UnknownDevice {
        /// Device address, `AA:BB:CC:DD:EE:FF`.
        peer: String,
    },

    /// The device is known but not paired.
    #[error("Bluetooth device {peer} is not paired with this adapter")]
    NotPaired {
        /// Device address, `AA:BB:CC:DD:EE:FF`.
        peer: String,
    },

    /// The phone's SDP records do not list the iPhone iAP2 service.
    #[error(
        "{peer} does not offer the iAP2 service (UUID 00000000-deca-fade-deca-deafdecacafe). \
         Check that it is an iPhone with CarPlay enabled; removing and re-pairing the device \
         makes BlueZ read its services again"
    )]
    Iap2Unavailable {
        /// Device address, `AA:BB:CC:DD:EE:FF`.
        peer: String,
    },

    /// An iAP2 channel to the phone is already open (or being opened).
    #[error(
        "an iAP2 connection to {peer} is already open or being opened; close the existing \
         stream first"
    )]
    AlreadyConnected {
        /// Device address, `AA:BB:CC:DD:EE:FF`.
        peer: String,
    },

    /// Dialing the phone failed, for example because it is out of range or has Bluetooth
    /// off.
    #[error("could not open an iAP2 connection to {peer}")]
    Connect {
        /// Device address, `AA:BB:CC:DD:EE:FF`.
        peer: String,
        /// Underlying error.
        #[source]
        source: BoxError,
    },

    /// A BlueZ call failed for a reason not covered above.
    #[error("BlueZ failed to {operation}")]
    Bluez {
        /// What the crate was doing.
        operation: &'static str,
        /// Underlying BlueZ error.
        #[source]
        source: BoxError,
    },

    /// A local socket operation failed.
    #[error("could not {operation}")]
    Io {
        /// What the crate was doing.
        operation: &'static str,
        /// Underlying I/O error.
        #[source]
        source: std::io::Error,
    },
}

fn rfkill_hint(hard: bool) -> &'static str {
    if hard {
        "hard block from a hardware switch or firmware setting; enable Bluetooth there \
         (software cannot clear it)"
    } else {
        "soft block; run `rfkill unblock bluetooth` (needs root or the `rfkill` group)"
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rfkill_messages_name_the_fix() {
        let soft = Error::RfkillBlocked {
            adapter: "hci0".into(),
            soft: true,
            hard: false,
        };
        assert!(soft.to_string().contains("rfkill unblock bluetooth"));
        let hard = Error::RfkillBlocked {
            adapter: "hci0".into(),
            soft: true,
            hard: true,
        };
        assert!(hard.to_string().contains("hardware switch"));
    }
}
