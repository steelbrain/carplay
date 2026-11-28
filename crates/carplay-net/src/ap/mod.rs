//! WPA2-PSK SoftAP run by hostapd or, where hostapd is not installed, by wpa_supplicant.
//!
//! [`ApConfig`] describes the network; [`AccessPoint::start`] (Linux) checks the
//! environment, prepares the interface, runs the AP program as a supervised child, and
//! reports station events from its control socket.
//!
//! The AP either takes over an interface, or ([`ApConfig::parent`]) runs on a virtual
//! interface it creates on the same radio as another one, which keeps its own Wi-Fi
//! connection.
//!
//! ```no_run
//! # #[cfg(target_os = "linux")]
//! # async fn demo() -> carplay_net::Result<()> {
//! use carplay_net::ap::{AccessPoint, ApConfig, ApEvent};
//!
//! let ap = AccessPoint::start(ApConfig::new("wlan0", "CarPlay-1234", "s3cret-passphrase")).await?;
//! let mut events = ap.subscribe();
//! while let Ok(event) = events.recv().await {
//!     if let ApEvent::StationConnected(mac) = event {
//!         println!("joined: {}", carplay_net::mac::format(&mac));
//!         break;
//!     }
//! }
//! ap.shutdown().await
//! # }
//! ```
//!
//! What `start` changes, and `shutdown` (or drop) undoes:
//!
//! - With [`ApConfig::parent`]: the virtual interface is created (nl80211) with an address
//!   of its own, and NetworkManager is told to leave it alone; it is deleted afterwards,
//!   which also drops its addresses and settings. The parent is not touched.
//! - NetworkManager: a managed interface is set unmanaged at runtime (`nmcli device set
//!   <if> managed no`) and handed back afterwards. NetworkManager is never restarted.
//! - IPv6 on the interface: `disable_ipv6` set to 0 and `addr_gen_mode` from 1 (none) to 0
//!   (EUI-64) if needed, so the interface has the link-local address CarPlay uses. Original
//!   values are restored and link-local addresses that appeared are removed.
//! - The link is set up if it was down, and set down again afterwards.
//! - The AP program switches the interface to AP mode and back. If it dies without switching
//!   back (for example SIGKILL), cleanup sets the interface to managed mode itself.
//! - The IPv4 address is added unless already present; only an address this crate added is
//!   removed.
//! - A 0700 runtime directory holds the AP program's config (0600, it contains the
//!   passphrase) and control sockets; it is deleted afterwards.
//!
//! Nothing outside the AP's interface is touched: no routes beyond the subnet routes the
//! kernel adds with the address, and no other interfaces.

mod config;
// The renderer and the `iw` parser are used by `AccessPoint` (Linux only); elsewhere they
// are compiled for their unit tests.
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
mod hostapd_conf;
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
mod phy;
pub mod udev;
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
mod wpa_supplicant_conf;

#[cfg(target_os = "linux")]
mod access_point;
#[cfg(target_os = "linux")]
mod ctrl;
#[cfg(target_os = "linux")]
mod nm;
#[cfg(target_os = "linux")]
mod preflight;
#[cfg(target_os = "linux")]
mod rundir;

#[cfg(target_os = "linux")]
pub use access_point::AccessPoint;
pub use config::{
    ApConfig, Backend, Band, apple_device_ie, channel_frequency, channel_from_frequency,
    is_dfs_channel,
};

use crate::MacAddr;

/// Events from a running [`AccessPoint`](crate::ap).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum ApEvent {
    /// A station completed association and the WPA2 handshake.
    StationConnected(MacAddr),
    /// A station left or was disconnected.
    StationDisconnected(MacAddr),
    /// The AP program disabled the AP (for example after a driver error) but is still
    /// running.
    Disabled,
    /// The AP program (hostapd or wpa_supplicant) exited; the AP is down. `code` is its exit
    /// code, `None` if killed by a signal.
    ProgramExited {
        /// Exit code, if it exited normally.
        code: Option<i32>,
    },
}
