//! BlueZ integration: adapter setup, pairing agent, and the iAP2 RFCOMM profile.
//!
//! An iPhone starts wireless CarPlay over Bluetooth. The first time, it pairs with the
//! head unit, finds the iAP2 service in the head unit's SDP records, and opens an RFCOMM
//! channel that carries iAP2. After that the head unit reconnects by dialing the phone's
//! own iAP2 service. This crate does the head-unit side of both on Linux, through BlueZ:
//!
//! - powers the adapter;
//! - makes it visible as the receiver only during a pairing window
//!   (`Bluetooth::open_pairing_window`): sets its alias, sets the Class of Device to Car
//!   Audio where permitted (see below), and makes it discoverable and pairable with BlueZ
//!   timeouts. Outside a window the host keeps its own alias, class and discoverability;
//! - while visible, registers a pairing agent (capability `DisplayYesNo`) as the default
//!   agent. It auto-confirms numeric comparison, logs the passkey and reports it as
//!   [`BluetoothEvent::PasskeyConfirmation`], accepts just-works pairing, and authorizes
//!   the iAP2 service (other services only for devices that are already paired). Devices
//!   that pair while it is registered are marked trusted, so their later connections need
//!   no agent;
//! - registers the iAP2 RFCOMM server profile (UUID [`IAP2_SERVICE_UUID`]) with an
//!   explicit SDP record built by [`iap2_service_record`], and hands every incoming
//!   RFCOMM connection to the caller as an `Iap2Connection`;
//! - registers a client profile for the phone's iAP2 service ([`IAP2_DEVICE_UUID`]) so
//!   `Bluetooth::connect_iap2` can dial a paired phone, and lists dialable phones with
//!   `Bluetooth::paired_devices`;
//! - registers a record for [`CARPLAY_SERVICE_UUID`] (built by [`carplay_service_record`])
//!   so BlueZ lists that UUID in the extended inquiry response;
//! - drops a phone's Bluetooth connection on request (`Bluetooth::disconnect`), forgets a
//!   paired phone (`Bluetooth::remove_device`), and
//!   reports pairing, connect, and disconnect events with the peer address.
//!
//! Only Linux has an implementation. On other systems the crate builds with just the
//! portable pieces (configuration, events, errors, SDP record builders) so that dependent
//! crates and their tests still compile.
//!
//! ```no_run
//! # #[cfg(target_os = "linux")]
//! # async fn run() -> Result<(), carplay_bluetooth::Error> {
//! use carplay_bluetooth::{Bluetooth, BluetoothConfig};
//!
//! let (bt, mut connections) = Bluetooth::start(BluetoothConfig::default()).await?;
//! let mac = bt.address(); // for the iAP2 identification message
//!
//! // Reconnect to a phone that paired before, if one is around.
//! for phone in bt.paired_devices().await? {
//!     if let Ok(conn) = bt.connect_iap2(phone.address).await {
//!         // run iAP2 on conn.stream
//! #       drop(conn);
//!         break;
//!     }
//! }
//! // Otherwise wait for a phone to connect (first pairing).
//! while let Some(conn) = connections.recv().await {
//!     // conn.stream is AsyncRead + AsyncWrite; run the iAP2 link layer on it.
//! #   drop(conn);
//! #   break;
//! }
//! bt.shutdown().await?;
//! # let _ = mac;
//! # Ok(())
//! # }
//! ```
//!
//! # Why `bluer`
//!
//! BlueZ is driven over D-Bus. The two maintained Rust options are `bluer` (the BlueZ
//! project's own bindings, built on `dbus-rs`/libdbus) and `zbus` (a pure-Rust D-Bus
//! implementation). This crate uses `bluer` because:
//!
//! - **RFCOMM fd passing.** BlueZ hands each connection over as a file descriptor in
//!   `Profile1.NewConnection`. `bluer::rfcomm::Profile` receives it and wraps it as a
//!   Tokio `AsyncRead`/`AsyncWrite` RFCOMM stream. With `zbus` the crate would receive a
//!   raw fd and need `unsafe` (or a misuse of `UnixStream`) to turn an `AF_BLUETOOTH`
//!   socket into an async stream; this workspace allows `unsafe` only in the media FFI.
//! - **Agent support.** `bluer::agent::Agent` implements `org.bluez.Agent1`, including
//!   request cancellation, and derives the IO capability from the handlers that are set.
//!   With `zbus` that interface, the `Profile1` interface, and the property plumbing would
//!   all be hand-written here.
//! - **Runtime dependencies.** `bluer` links `libdbus-1.so.3` dynamically. bluetoothd links
//!   the same library and BlueZ packages depend on it, so any machine that can run this
//!   crate already has it; a "just run the binary" user needs nothing extra. Building
//!   needs the libdbus headers and `pkg-config` (`libdbus-1-dev` on Debian, `dbus` on
//!   Arch). The `vendored-dbus` feature compiles libdbus from source and links it
//!   statically instead, which removes both the build-time and the run-time dependency
//!   (it needs a C compiler).
//! - **Maintenance.** `bluer` lives in the BlueZ GitHub organisation and tracks BlueZ's
//!   D-Bus API. Its last release (0.17.4) is from mid-2025; the D-Bus interfaces used here
//!   (`Adapter1`, `Agent1`, `AgentManager1`, `Profile1`, `ProfileManager1`) have been
//!   stable across BlueZ 5.x. `zbus` is more actively released, but this crate would
//!   then own more code that mirrors BlueZ's API.
//!
//! # Permissions
//!
//! | What | Needs |
//! | --- | --- |
//! | Talk to bluetoothd | Allowed by the D-Bus policy for `org.bluez` (`/usr/share/dbus-1/system.d/bluetooth.conf`). Upstream BlueZ's policy allows every user; some distributions limit it to root and a group such as `bluetooth`. Denials surface as [`Error::PermissionDenied`]. |
//! | Probe RFCOMM channels | Nothing beyond a kernel with RFCOMM support. |
//! | Power on a blocked adapter | Not done: an rfkill block is reported as [`Error::RfkillBlocked`]. |
//! | Set the Class of Device | The `btmgmt` tool, run as a child process, must hold `CAP_NET_ADMIN`: root, or `CAP_NET_ADMIN` as an ambient capability (the `carplay` binary raises its file capabilities to ambient). Skipped with a warning otherwise. |
//!
//! # Class of Device
//!
//! A CarPlay head unit reports Class of Device `0x200420`: service bit 21 (Audio),
//! major class Audio/Video (`0x04`), minor class Car audio (`0x08`).
//! A stock BlueZ host reports a computer class
//! instead (`0x7c0104`, a desktop, on the build rig).
//! BlueZ offers no D-Bus way to set it (`Adapter1.Class` is read-only). The kernel's mgmt
//! interface can (Set Device Class), but binding an `AF_BLUETOOTH` control socket needs
//! `unsafe`, so this crate runs BlueZ's `btmgmt` tool (`btmgmt --index N class 4 32`) and
//! then checks `Adapter1.Class`. If `btmgmt` is missing or the process lacks
//! `CAP_NET_ADMIN`, it logs a warning and continues with the class unchanged.
//! `Bluetooth::shutdown` puts the old class back.
//!
//! Only the major and minor class can be set. The kernel computes the service bits from
//! the UUIDs bluetoothd registers: the Audio bit comes from a Headset or Handsfree record
//! (for example PipeWire's HFP/HSP support), so without one the class is `0x000420`
//! rather than `0x200420`; other audio or telephony profiles add their own bits. The
//! records this crate registers use 128-bit UUIDs, which carry no service bits.
//!
//! bluetoothd does not overwrite the class while it runs: it sends its configured class
//! (from `Class=` in `main.conf`, or from the chassis type that its `hostname` plugin
//! reads from systemd-hostnamed) only when it initialises the adapter and when that
//! chassis type changes. The kernel keeps the class across power cycles. So the class
//! stays Car Audio until bluetoothd restarts, the adapter is re-plugged, or the chassis
//! type changes. To make it permanent instead, set `Class = 0x200420` in
//! `/etc/bluetooth/main.conf`.
//!
//! # Cleanup
//!
//! `Bluetooth::shutdown` closes an open pairing window, unregisters the profiles (and waits
//! until BlueZ drops the iAP2 and CarPlay records), unregisters the agent, and restores the
//! alias, pairable and discoverable state (including timeouts), the Class of Device, and
//! power, touching only what `start` or the window changed. Dropping a `Bluetooth` without
//! calling it does the same from a background task if a Tokio runtime is still running.
//!
//! bluetoothd keeps its own reference to each RFCOMM socket it hands over, so closing a
//! descriptor alone would not end the channel; dropping an `Iap2Stream` therefore shuts
//! the socket down, which closes the channel for both holders.
//!
//! If the process dies, bluetoothd removes the agent and the profiles on its own when the
//! process's D-Bus connection closes. Adapter properties are not tied to a connection,
//! though. A pairing window's discoverable and pairable timeouts still run out in BlueZ,
//! but the alias and class stay; store the [`AdapterRestore`] that
//! `Bluetooth::open_pairing_window` returns and pass it back as
//! [`BluetoothConfig::repair`] at the next start to put them back.
//!
//! # Addresses
//!
//! Bluetooth addresses are `[u8; 6]`, most significant byte first, the order in which they
//! are printed: `AA:BB:CC:DD:EE:FF` is `[0xAA, 0xBB, 0xCC, 0xDD, 0xEE, 0xFF]`.
//!
//! # Limits
//!
//! BlueZ registers an external profile on every adapter, so on a machine with several
//! adapters the iAP2 record is published on all of them and connections from any of them
//! are delivered. The agent only accepts pairing for the configured adapter.

#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
mod btmgmt;
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
mod class;
mod config;
mod device;
mod error;
mod event;
mod record;
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
mod rfkill;

#[cfg(target_os = "linux")]
mod linux;

pub use config::{AdapterRestore, BluetoothConfig, DEFAULT_ALIAS, MAX_ALIAS_LEN};
pub use device::PairedDevice;
pub use error::{BoxError, Error};
pub use event::BluetoothEvent;
pub use record::{
    CARPLAY_SERVICE_NAME, CARPLAY_SERVICE_UUID, DEFAULT_SERVICE_NAME, IAP2_DEVICE_UUID,
    IAP2_SERVICE_UUID, MAX_RFCOMM_CHANNEL, MAX_SERVICE_NAME_LEN, MIN_RFCOMM_CHANNEL,
    carplay_service_record, iap2_service_record,
};

#[cfg(target_os = "linux")]
pub use linux::{Bluetooth, Iap2Connection, Iap2Stream};

/// Formats a Bluetooth address the usual way, `AA:BB:CC:DD:EE:FF`.
pub fn format_address(addr: [u8; 6]) -> String {
    addr.iter()
        .map(|byte| format!("{byte:02X}"))
        .collect::<Vec<_>>()
        .join(":")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn formats_address() {
        assert_eq!(
            format_address([0x9c, 0x12, 0x21, 0xd7, 0x25, 0x81]),
            "9C:12:21:D7:25:81"
        );
    }
}
