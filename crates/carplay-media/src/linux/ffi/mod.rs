//! All of the crate's `unsafe` code lives in this module tree (the workspace denies
//! `unsafe_code` everywhere else). Each block carries a `// SAFETY:` comment.
//!
//! - [`avshim`]: bindings to `csrc/avshim.c` (libavcodec) and safe owner types for a decoder
//!   and for a video frame taken out of it.
//! - [`opus`]: the libopus encoder (microphone audio) and a safe owner type.
//! - [`sdl`]: raw SDL calls that rust-sdl2 does not offer in a thread-safe form: audio devices
//!   usable from any thread (and restarts of SDL's audio driver when they are lost), the YUV
//!   conversion mode, and user event registration; and video texture uploads straight from a
//!   decoded picture's planes.

pub(crate) mod avshim;
pub(crate) mod opus;
pub(crate) mod sdl;
