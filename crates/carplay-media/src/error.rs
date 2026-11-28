//! Error type for the crate.

/// Errors from decoding, display, audio I/O, and input parsing.
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum MediaError {
    /// SDL reported an error (window, renderer, audio device, ...).
    #[error("SDL: {0}")]
    Sdl(String),

    /// libavcodec (through the C shim) reported an error.
    #[error("decoder ({context}): {message}")]
    Decoder {
        /// What the decoder was doing.
        context: &'static str,
        /// FFmpeg's description of the error.
        message: String,
    },

    /// libopus reported an error while encoding the microphone.
    #[error("encoder ({context}): {message}")]
    Encoder {
        /// What the encoder was doing.
        context: &'static str,
        /// libopus's description of the error.
        message: String,
    },

    /// Malformed video data (decoder configuration record, length-prefixed or Annex-B
    /// stream).
    #[error("invalid video data: {0}")]
    InvalidVideo(String),

    /// An audio format this crate cannot handle (rate, channel count, frame length, ...).
    #[error("invalid audio format: {0}")]
    InvalidAudioFormat(String),

    /// An invalid [`UiConfig`](crate::UiConfig).
    #[error("invalid UI configuration: {0}")]
    InvalidConfig(String),

    /// The audio device is gone: SDL was shut down (for example `run_ui` returned), or SDL
    /// lost the playback device (unplugged, or the sound server went away) and it was closed.
    /// Open the output again to go on playing.
    #[error("audio device closed: SDL was shut down or lost the device")]
    AudioClosed,

    /// A helper thread could not be started.
    #[error("thread: {0}")]
    Thread(String),

    /// This build has no native media backend (anything but Linux).
    #[error("not supported on this platform: {0}")]
    Unsupported(&'static str),
}
