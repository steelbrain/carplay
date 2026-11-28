//! Sans-IO implementation of iAP2, the accessory protocol Apple devices speak over Bluetooth
//! (RFCOMM), USB, and serial transports.
//!
//! - [`link`]: framing, link synchronization, acknowledgement and retransmission;
//! - [`control`]: control-session messages, stream reassembly, identifiers and typed
//!   message builders/parsers, including the metadata the device pushes (Now Playing,
//!   route guidance, calls, power);
//! - [`file_transfer`]: the file transfer session that carries Now Playing artwork;
//! - [`accessory`]: the head unit's side of the wireless CarPlay bootstrap (identification,
//!   MFi authentication, Wi-Fi credentials, CarPlay start session) and the metadata
//!   subscriptions after it;
//! - [`device`]: a simulated Apple device driving that bootstrap, for tests and the
//!   simulator;
//! - [`shared_network`]: shared-network mode (the iPhone and the receiver on the user's own
//!   WPA2 network, no access point of the receiver's): which networks qualify and what
//!   0x5703 and 0x4301 then carry.
//!
//! Nothing here performs I/O: callers feed bytes and timestamps in and drain bytes, events
//! and deadlines out, which keeps every protocol path unit-testable.
//!
//! With the `serde` feature, the metadata types implement `serde::Serialize` (camelCase
//! field names, enums as camelCase strings, absent attributes left out).

pub mod accessory;
pub mod control;
pub mod device;
pub mod file_transfer;
pub mod link;
pub mod shared_network;
