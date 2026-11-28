//! Stand-ins for the Linux backends so code using this crate still builds elsewhere. Every
//! constructor returns [`MediaError::Unsupported`]; the handle types cannot be created.

use std::convert::Infallible;
use std::sync::mpsc::Receiver;
use std::time::Duration;

use tokio::sync::mpsc::UnboundedSender;

use crate::{AudioFormat, MediaError, UiCommand, UiConfig, UiEvent};

const UNSUPPORTED: &str = "the SDL/libavcodec backend is only built on Linux";

/// See the Linux implementation; always fails here.
pub fn render_home(
    _width: u32,
    _height: u32,
    _model: &carplay_ui::HomeModel,
    _setup: impl FnOnce(&mut carplay_ui::HomeUi),
) -> Result<Vec<u8>, MediaError> {
    Err(MediaError::Unsupported(UNSUPPORTED))
}

/// See the Linux implementation; always fails here.
pub fn run_ui(
    _cfg: UiConfig,
    _commands: Receiver<UiCommand>,
    _events: UnboundedSender<UiEvent>,
) -> Result<(), MediaError> {
    Err(MediaError::Unsupported(UNSUPPORTED))
}

/// See the Linux implementation; cannot be opened here.
#[derive(Debug)]
pub struct AudioOutput {
    never: Infallible,
}

impl AudioOutput {
    /// Always fails on this platform.
    pub fn open(_format: AudioFormat) -> Result<Self, MediaError> {
        Err(MediaError::Unsupported(UNSUPPORTED))
    }

    /// Unreachable: no `AudioOutput` exists on this platform.
    pub fn format(&self) -> AudioFormat {
        match self.never {}
    }

    /// Unreachable: no `AudioOutput` exists on this platform.
    pub fn push(&mut self, _data: &[u8], _timestamp: u32) -> Result<(), MediaError> {
        match self.never {}
    }

    /// Unreachable: no `AudioOutput` exists on this platform.
    pub fn set_volume(&self, _volume: f32) {
        match self.never {}
    }

    /// Unreachable: no `AudioOutput` exists on this platform.
    pub fn ramp_volume(&self, _volume: f32, _duration: Duration) {
        match self.never {}
    }

    /// Unreachable: no `AudioOutput` exists on this platform.
    pub fn volume(&self) -> f32 {
        match self.never {}
    }

    /// Unreachable: no `AudioOutput` exists on this platform.
    pub fn flush(&mut self) {
        match self.never {}
    }

    /// Unreachable: no `AudioOutput` exists on this platform.
    pub fn queued_duration(&self) -> Duration {
        match self.never {}
    }

    /// Unreachable: no `AudioOutput` exists on this platform.
    pub fn set_playout(&mut self, _range: crate::PlayoutRange) {
        match self.never {}
    }

    /// Unreachable: no `AudioOutput` exists on this platform.
    pub fn jitter(&self) -> Duration {
        match self.never {}
    }

    /// Unreachable: no `AudioOutput` exists on this platform.
    pub fn cushion(&self) -> Duration {
        match self.never {}
    }

    /// Unreachable: no `AudioOutput` exists on this platform.
    pub fn underruns(&self) -> u64 {
        match self.never {}
    }

    /// Unreachable: no `AudioOutput` exists on this platform.
    pub fn dropped_packets(&self) -> u64 {
        match self.never {}
    }

    /// Unreachable: no `AudioOutput` exists on this platform.
    pub fn trimmed_packets(&self) -> u64 {
        match self.never {}
    }

    /// Unreachable: no `AudioOutput` exists on this platform.
    pub fn max_lead(&self) -> Duration {
        match self.never {}
    }

    /// Unreachable: no `AudioOutput` exists on this platform.
    pub fn heard(&self) -> Option<u32> {
        match self.never {}
    }

    /// Unreachable: no `AudioOutput` exists on this platform.
    pub fn late_packets(&self) -> u64 {
        match self.never {}
    }

    /// Unreachable: no `AudioOutput` exists on this platform.
    pub fn concealed(&self) -> Duration {
        match self.never {}
    }
}

/// See the Linux implementation; cannot be opened here.
#[derive(Debug)]
pub struct OpusEncoder {
    never: Infallible,
}

impl OpusEncoder {
    /// Always fails on this platform.
    pub fn new(_sample_rate: u32, _channels: u8) -> Result<Self, MediaError> {
        Err(MediaError::Unsupported(UNSUPPORTED))
    }

    /// Unreachable: no `OpusEncoder` exists on this platform.
    pub fn frame_samples(&self) -> u32 {
        match self.never {}
    }

    /// Unreachable: no `OpusEncoder` exists on this platform.
    pub fn channels(&self) -> u8 {
        match self.never {}
    }

    /// Unreachable: no `OpusEncoder` exists on this platform.
    pub fn encode(&mut self, _pcm: &[i16]) -> Result<&[u8], MediaError> {
        match self.never {}
    }
}

/// See the Linux implementation; cannot be opened here.
#[derive(Debug)]
pub struct AudioInput {
    never: Infallible,
}

impl AudioInput {
    /// Always fails on this platform.
    pub fn open(
        _sample_rate: u32,
        _channels: u8,
        _frames_per_chunk: u32,
    ) -> Result<(Self, tokio::sync::mpsc::Receiver<crate::CaptureChunk>), MediaError> {
        Err(MediaError::Unsupported(UNSUPPORTED))
    }

    /// Unreachable: no `AudioInput` exists on this platform.
    pub fn sample_rate(&self) -> u32 {
        match self.never {}
    }

    /// Unreachable: no `AudioInput` exists on this platform.
    pub fn channels(&self) -> u8 {
        match self.never {}
    }

    /// Unreachable: no `AudioInput` exists on this platform.
    pub fn frames_per_chunk(&self) -> u32 {
        match self.never {}
    }

    /// Unreachable: no `AudioInput` exists on this platform.
    pub fn dropped_chunks(&self) -> u64 {
        match self.never {}
    }
}
