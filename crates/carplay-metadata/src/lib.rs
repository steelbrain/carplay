//! What the phone reports besides video and audio, for the Linux receiver (its preview page)
//! and the Android app: [`Metadata`] is the JSON document (phone details, resource
//! ownership, audio streams, iAP2 now playing, route guidance and calls, a log of recent
//! raw events) with album artwork kept apart; [`Reported`] merges the iAP2 updates into it.

pub mod metadata;
pub mod reported;

pub use metadata::{Artwork, Metadata, dictionary_to_json, plist_to_json};
pub use reported::Reported;
