//! A small DHCPv4 server (RFC 2131 / RFC 2132) for the AP's subnet.
//!
//! - [`packet`]: message parsing and encoding.
//! - [`DhcpEngine`]: the sans-IO server (allocation, leases, replies).
//! - [`DhcpServer`] (Linux): runs the engine on UDP port 67, bound to one interface.
//!
//! Supported: DISCOVER/OFFER, REQUEST in all four client states (SELECTING, INIT-REBOOT,
//! RENEWING, REBINDING), DECLINE, RELEASE, INFORM, NAK for requests outside the subnet,
//! client identifiers (option 61), relayed requests whose relay address
//! (`giaddr`) is in the served subnet (others are ignored: there is no other subnet to give
//! addresses from), option overload, and long options.
//! Addresses are stable per client: a client gets its previous address back, and a new
//! client's first address is chosen by hashing its MAC, so it survives server restarts
//! without a lease file.

mod engine;
pub mod packet;
#[cfg(target_os = "linux")]
mod runner;

pub use engine::{
    Destination, DhcpConfig, DhcpEngine, Lease, LeaseEvent, LeaseEventKind, Outcome, Reply,
};
#[cfg(target_os = "linux")]
pub use runner::DhcpServer;
