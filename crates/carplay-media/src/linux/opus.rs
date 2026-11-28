//! Opus encoding of microphone audio.

use crate::MediaError;
use crate::linux::ffi::opus::Encoder;

/// Encodes 16-bit PCM into Opus packets of 20 ms each, as CarPlay's call and Siri streams
/// want the microphone over Wi-Fi (the phone uses one format for both directions and picks
/// Opus).
///
/// The encoder runs in libopus's VoIP mode at complexity 8, at 32 kbit/s up to 16 kHz,
/// 48 kbit/s at 24 kHz and 64 kbit/s at 48 kHz.
#[derive(Debug)]
pub struct OpusEncoder {
    inner: Encoder,
    sample_rate: u32,
    channels: u8,
}

impl OpusEncoder {
    /// Opens an encoder for `sample_rate` (8, 12, 16, 24 or 48 kHz) and 1 or 2 channels.
    pub fn new(sample_rate: u32, channels: u8) -> Result<Self, MediaError> {
        if !matches!(sample_rate, 8_000 | 12_000 | 16_000 | 24_000 | 48_000) {
            return Err(MediaError::InvalidAudioFormat(format!(
                "Opus rate {sample_rate} Hz (expected 8, 12, 16, 24 or 48 kHz)"
            )));
        }
        if !(1..=2).contains(&channels) {
            return Err(MediaError::InvalidAudioFormat(format!(
                "{channels} Opus channels (expected 1 or 2)"
            )));
        }
        let bitrate = match sample_rate {
            48_000 => 64_000,
            24_000 => 48_000,
            _ => 32_000,
        };
        Ok(Self {
            inner: Encoder::new(sample_rate, channels, bitrate)?,
            sample_rate,
            channels,
        })
    }

    /// Samples per channel in one 20 ms frame; also the RTP timestamp step, which counts at
    /// the stream's own rate.
    pub fn frame_samples(&self) -> u32 {
        self.sample_rate / 50
    }

    /// Interleaved channels per frame.
    pub fn channels(&self) -> u8 {
        self.channels
    }

    /// Encodes one 20 ms frame of interleaved samples (`frame_samples() * channels()` of them)
    /// and returns the packet.
    pub fn encode(&mut self, pcm: &[i16]) -> Result<&[u8], MediaError> {
        let expected = self.frame_samples() as usize * usize::from(self.channels);
        if pcm.len() != expected {
            return Err(MediaError::InvalidAudioFormat(format!(
                "{} samples for a 20 ms Opus frame (expected {expected})",
                pcm.len()
            )));
        }
        self.inner.encode(pcm)
    }
}
