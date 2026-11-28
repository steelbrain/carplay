//! The native half of the Android receiver app.
//!
//! Rust owns the protocol: the iAP2 accessory (over Bluetooth bytes the app pumps, and inside
//! the CarPlay session), the CarPlay control server and session, pairing state, and the
//! metadata document. The app (Kotlin) owns the platform: Bluetooth sockets, the Wi-Fi Direct
//! group, Bonjour (`NsdManager`), `MediaCodec`, `AudioTrack`/`AudioRecord`, the screen and
//! touch input. They talk through [`bridge`]: the app calls `rs.carplay.receiver.Native`
//! functions, and the receiver calls back into the app's `NativeCallbacks` object.
//!
//! Everything except the JNI glue in [`bridge`] is plain Rust and tested on the host; [`runtime`] is the
//! Android counterpart of the Linux binary's `app.rs`.

pub mod audio;
pub mod bridge;
pub mod config;
pub mod home;
pub mod iap2;
pub mod input;
pub mod language;
pub mod logging;
pub mod output;
pub mod playout;
pub mod runtime;
pub mod shared;
pub mod state;
pub mod video;
