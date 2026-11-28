//! Video decode and display, audio playback and capture, and touch input for the head unit UI.
//!
//! # Pieces
//!
//! - [`run_ui`] owns the window: it decodes the CarPlay screen stream (H.264 or HEVC), shows
//!   it letterboxed with vsync, and reports touches (mouse emulates one finger; touchscreens
//!   give up to two) and a few test keys as [`UiEvent`]s. When there is no video it shows the
//!   home screen ([`carplay_ui::HomeUi`], egui meshes drawn with SDL's renderer) for the
//!   [`HomeModel`](carplay_ui::HomeModel) last sent, and reports what the user does there as
//!   [`UiEvent::Home`]. Async code drives it with [`UiCommand`]s. [`render_home`] draws the
//!   home screen into an image (screenshots, tests).
//! - [`AudioOutput`] decodes and plays one audio stream (AAC LC, AAC ELD, Opus, Apple
//!   Lossless, or 16- or 24-bit PCM) in 32-bit float from decoder to device; several can be open at once.
//!   [`AudioInput`] captures the microphone in fixed-size chunks.
//! - Portable helpers: [`h264`], [`hevc`] and [`nal`] (configuration records and NAL
//!   framing), [`audio_specific_config`] / [`opus_head`] / [`alac_atom`] (decoder headers
//!   CarPlay does not send), and [`layout::Letterbox`] (window-to-screen coordinate mapping).
//!
//! # Backends
//!
//! On Linux, windowing, input and audio go through SDL2 (the system library, which may be
//! sdl2-compat over SDL 3), so the UI runs under Wayland, X11, or bare KMS/DRM
//! (`SDL_VIDEODRIVER=kmsdrm`). Decoding uses libavcodec through a small C shim
//! (`csrc/avshim.c`) compiled against the system FFmpeg headers. On other platforms
//! [`run_ui`], [`AudioOutput::open`] and [`AudioInput::open`] return
//! [`MediaError::Unsupported`].
//!
//! # Threads and SDL
//!
//! SDL wants video initialized and events pumped on the main thread, so [`run_ui`] must be
//! called there and blocks until the UI ends; run the async runtime on other threads (for
//! example `tokio::runtime::Runtime::new()` plus `spawn`, then `run_ui` on `main`). Decoding
//! happens on a worker thread `run_ui` starts.
//!
//! [`AudioOutput`] and [`AudioInput`] are `Send` and are meant to live in tokio tasks. They
//! use SDL's thread-safe audio functions directly instead of rust-sdl2's `!Send` wrappers.
//! All SDL subsystem setup and teardown done by this crate (including what `run_ui` does
//! through rust-sdl2) is serialized by one process-wide lock, because SDL's subsystem
//! reference counts are not atomic. `run_ui` initializes the audio subsystem on the main
//! thread at startup; audio opened before that (or without a UI) initializes it on the
//! calling thread, which SDL allows for audio on Linux. When `run_ui` returns it closes every
//! audio device before SDL shuts down: outputs then return [`MediaError::AudioClosed`], and
//! microphones close their chunk channels. Devices opened after that start SDL's audio again.
//! An output whose device SDL has lost (unplugged, or the sound server went away) closes it
//! and returns [`MediaError::AudioClosed`] too; open it again to go on playing. A microphone
//! whose device SDL has lost closes its chunk channel. If no device opens after SDL lost one
//! (the sound server is restarting), SDL's audio is restarted until one does, at most every
//! 4 s, and outputs and microphones opened meanwhile wait for it instead of failing. If no
//! device opens while `run_ui` holds SDL's audio and no device is open (the sound server may
//! have restarted while nothing played), SDL's audio is restarted once and the device tried
//! again. Those restarts are SDL 2's: under sdl2-compat, SDL 3 moves the audio of a lost
//! default device to the next default device itself, and SDL's audio is never restarted, so
//! a sound server restart while the window is up and no device is open leaves every later
//! device unopened until the receiver restarts.

pub mod audio_format;
mod error;
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
mod frame;
pub mod h264;
pub mod hevc;
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
mod input;
pub mod layout;
pub mod nal;
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
mod pcm;
pub mod playout;
mod types;

#[cfg(target_os = "android")]
#[allow(unsafe_code)]
pub mod android_gl;
#[cfg(target_os = "linux")]
mod linux;
#[cfg(not(target_os = "linux"))]
mod stub;

pub use audio_format::{
    ALAC_MAX_FRAME_LENGTH, AudioCodec, AudioFormat, DEFAULT_CUSHION, DEFAULT_MAX_CUSHION,
    alac_atom, audio_specific_config, db_to_gain, opus_head,
};
pub use error::MediaError;
pub use frame::{ColorSpace, PixelFormat, VideoFrameView};
#[cfg(target_os = "linux")]
pub use linux::{
    AudioDecoder, AudioInput, AudioOutput, OpusEncoder, PcmInfo, VideoDecoder, libavcodec_version,
    render_home, run_ui,
};
pub use playout::PlayoutRange;
#[cfg(not(target_os = "linux"))]
pub use stub::{AudioInput, AudioOutput, OpusEncoder, render_home, run_ui};
pub use types::{
    CaptureChunk, Key, NavKey, ScreenInfo, TouchEvent, UiCommand, UiConfig, UiEvent, VideoCodec,
    screen_info,
};
