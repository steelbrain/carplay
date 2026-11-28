//! Native backends: libavcodec (through `csrc/avshim.c`), libopus and SDL2.

mod audio;
mod decoder;
#[allow(unsafe_code)]
mod ffi;
mod home;
mod opus;
mod ui;

pub use audio::{AudioInput, AudioOutput};
pub use decoder::{AudioDecoder, PcmInfo, VideoDecoder};
pub use home::render_home;
pub use opus::OpusEncoder;
pub use ui::run_ui;

/// Version of the libavcodec the crate is linked against, as `(major, minor, micro)`.
pub fn libavcodec_version() -> (u32, u32, u32) {
    ffi::avshim::avcodec_version()
}
