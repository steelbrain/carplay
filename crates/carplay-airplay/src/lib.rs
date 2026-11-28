//! The CarPlay session server: the AirPlay-derived protocol an iPhone speaks to a head unit
//! once it has joined the head unit's network.
//!
//! - [`Receiver`]: binds the control port and runs a session per phone connection;
//! - [`PairingWindow`]: whether iPhones that have not paired before may pair;
//! - [`session`]: the session's events and the handle that drives it;
//! - [`invite`]: the "CarPlay Control" invite that asks a phone to connect;
//! - [`info`]: the `/info` dictionary and Bonjour TXT record;
//! - [`hid`]: HID descriptors and reports for touch, knob and media buttons;
//! - [`screen`], [`rtp`], [`timing`]: stream codecs.
//!
//! The session flow: pair-setup (on every connection; a phone that has not paired before
//! only while the [`PairingWindow`] is open) and pair-verify, after which the control
//! channel is encrypted; `/auth-setup` (MFi proof); session SETUP (event, timing and
//! keep-alive ports), only after pair-verify against a stored pairing; `/info`; RECORD;
//! stream SETUPs; then steady-state commands.

pub mod audio_format;
pub mod data_message;
pub mod hid;
pub mod info;
pub mod invite;
pub mod knob;
mod net;
mod pairing;
pub mod playback;
mod plist_ext;
pub mod rtp;
pub mod rtsp;
pub mod screen;
mod server;
pub mod session;
pub mod timing;

pub use net::check_port;
pub use pairing::{PAIRING_GRACE, PairingWindow};
pub use server::{Receiver, ReceiverServices};
