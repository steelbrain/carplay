//! Linux network plumbing for wireless CarPlay: SoftAP (hostapd or wpa_supplicant), DHCP
//! server, interface setup, and mDNS.
//!
//! A wireless CarPlay head unit runs its own Wi-Fi network. After the iPhone receives the
//! credentials over iAP2, it joins that network, gets an IPv4 address by DHCP, and finds the
//! head unit's services over Bonjour (mDNS on the same interface, IPv4 and IPv6 link-local).
//! This crate provides those pieces:
//!
//! - [`ap`]: a WPA2-PSK SoftAP ([`ap::AccessPoint`]) run by hostapd or wpa_supplicant,
//!   with preflight checks, NetworkManager hand-off, interface addressing, and station
//!   events from the program's control socket. It can run on a virtual interface beside the
//!   host's own Wi-Fi connection.
//! - [`wifi`]: Wi-Fi interface details from nl80211 (type, radio, current channel, and the
//!   access point a station is associated with, with its information elements).
//! - [`radio`]: the access point's regulatory country and channel, chosen from the
//!   kernel's regulatory domain, the radio's channel flags (nl80211) and the time zone.
//! - [`dhcp`]: a small DHCPv4 server (RFC 2131/2132). The protocol core ([`dhcp::DhcpEngine`])
//!   is sans-IO and portable; [`dhcp::DhcpServer`] runs it on a tokio UDP socket bound to the
//!   interface.
//! - [`mdns`]: advertise and browse DNS-SD services on one interface only.
//! - [`iface`]: interface index, MAC address, IPv4 / IPv6 link-local address lookups, and
//!   the interface that carries the default route.
//! - `firewall`: admits inbound traffic on the access point interface while the receiver
//!   runs (firewalld or iptables, which covers ufw), and undoes it on exit. On a network the
//!   receiver shares with the host, it admits only the AirPlay port and then each phone
//!   that connects.
//! - `networkmanager`: the connection NetworkManager has active on an interface, with a
//!   Wi-Fi network's key management and saved passphrase (read over D-Bus, never changed).
//!
//! # Platform support
//!
//! The runtime parts (`ap::AccessPoint`, `dhcp::DhcpServer`, `mdns`, `iface`, `firewall`,
//! `networkmanager`) exist only on Linux. The configuration types, the hostapd config
//! renderer, the DHCP protocol core and the route table parser compile everywhere, so their
//! unit tests also run on macOS.
//!
//! # Privileges
//!
//! Starting the access point needs `CAP_NET_ADMIN` (addresses, link state, sysctls, virtual
//! interfaces), and the AP program, a child process, needs `CAP_NET_ADMIN` and `CAP_NET_RAW`
//! as ambient capabilities. The DHCP server binds UDP port 67 with `SO_BINDTODEVICE`, which
//! needs `CAP_NET_BIND_SERVICE` and `CAP_NET_RAW`. Root has all of them; the `carplay`
//! binary gets them as file capabilities from `carplay setup` and raises them to ambient.
//!
//! # Why `mdns-sd` instead of a custom responder
//!
//! [`mdns`] wraps the [`mdns-sd`](https://crates.io/crates/mdns-sd) crate rather than
//! implementing a responder here. It already implements the parts of RFC 6762 / 6763 that are
//! easy to get subtly wrong (probing and conflict renaming, announcements, known-answer
//! suppression, goodbye packets, cache expiry for browsing), and it has the two properties
//! this use needs:
//!
//! - **One interface only.** It reads `IP_PKTINFO` / `IPV6_PKTINFO` on every packet, so
//!   when only the AP interface is enabled it ignores traffic that the kernel delivers from
//!   other interfaces (Linux hands multicast to every socket that joined the group on any
//!   interface unless `IP_MULTICAST_ALL` is cleared), and it sends only on the enabled
//!   interface.
//! - **Link-local IPv6.** It publishes the interface's `fe80::/10` address in AAAA records
//!   and keeps the scope (interface index) on resolved addresses.
//!
//! It coexists with avahi-daemon: both bind UDP 5353 with `SO_REUSEADDR` (and
//! `SO_REUSEPORT`), so both receive every multicast packet. It also leaves
//! `IP_MULTICAST_LOOP` on, so avahi on the same host sees our records. The cost is a
//! dedicated daemon thread per [`mdns::Mdns`], which this crate bridges to async callers.

#![cfg_attr(docsrs, feature(doc_cfg))]

pub mod ap;
pub mod dhcp;
mod error;
pub mod iface;
pub mod mac;
pub mod radio;
pub mod wifi;

#[cfg(target_os = "linux")]
pub mod firewall;
#[cfg(target_os = "linux")]
pub mod mdns;
#[cfg(target_os = "linux")]
mod netlink;
#[cfg(target_os = "linux")]
pub mod networkmanager;
#[cfg(target_os = "linux")]
mod nl80211;
#[cfg(unix)]
pub mod program;
#[cfg(target_os = "linux")]
mod sysctl;

pub use error::{Error, Result};
pub use mac::MacAddr;
