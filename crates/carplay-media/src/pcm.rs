//! PCM helpers: wire PCM to interleaved float samples, channel remixing, and a gain with
//! linear ramps (for ducking). Decoded frames are converted by
//! [`AudioFrameView::append_to`](crate::frame::AudioFrameView::append_to).
//!
//! Playback works in 32-bit float from the decoder to the device, so 24-bit sources keep
//! their resolution and volume changes add no 16-bit rounding.

/// How uncompressed PCM is laid out on the wire.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct PcmLayout {
    /// 2 (16-bit) or 3 (packed 24-bit).
    pub(crate) bytes_per_sample: usize,
    /// Byte order of each sample.
    pub(crate) big_endian: bool,
}

/// Converts one integer sample (2 or 3 bytes) to a float in `-1.0..=1.0`.
#[expect(
    clippy::cast_precision_loss,
    reason = "24-bit integers are exact in f32"
)]
fn int_sample(bytes: &[u8], big_endian: bool) -> f32 {
    match *bytes {
        [a, b] => {
            let value = if big_endian {
                i16::from_be_bytes([a, b])
            } else {
                i16::from_le_bytes([a, b])
            };
            f32::from(value) / 32_768.0
        }
        [a, b, c] => {
            // Place the 24 bits at the top of an i32, then shift back to sign-extend.
            let value = if big_endian {
                i32::from_be_bytes([a, b, c, 0])
            } else {
                i32::from_le_bytes([0, a, b, c])
            } >> 8;
            value as f32 / 8_388_608.0
        }
        _ => 0.0,
    }
}

/// Appends integer PCM bytes to `out` as floats, keeping an incomplete trailing sample frame
/// (of `frame_bytes` bytes) in `carry` for the next call.
pub(crate) fn append_pcm(
    bytes: &[u8],
    layout: PcmLayout,
    frame_bytes: usize,
    carry: &mut Vec<u8>,
    out: &mut Vec<f32>,
) {
    let width = layout.bytes_per_sample.clamp(2, 3);
    let frame_bytes = frame_bytes.max(width);
    let convert = |sample: &[u8]| int_sample(sample, layout.big_endian);
    let mut data = bytes;
    if !carry.is_empty() {
        let need = frame_bytes.saturating_sub(carry.len());
        let take = need.min(data.len());
        carry.extend_from_slice(&data[..take]);
        data = &data[take..];
        if carry.len() < frame_bytes {
            return;
        }
        out.extend(carry.chunks_exact(width).map(convert));
        carry.clear();
    }
    let whole = data.len() - data.len() % frame_bytes;
    out.extend(data[..whole].chunks_exact(width).map(convert));
    carry.extend_from_slice(&data[whole..]);
}

/// A linear gain that can ramp towards a target over a number of sample frames.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct GainRamp {
    current: f32,
    target: f32,
    step: f32,
}

impl Default for GainRamp {
    fn default() -> Self {
        Self::new(1.0)
    }
}

impl GainRamp {
    /// A steady gain. Negative and NaN gains become 0.
    pub(crate) fn new(gain: f32) -> Self {
        let gain = sanitize(gain);
        Self {
            current: gain,
            target: gain,
            step: 0.0,
        }
    }

    /// Jumps to `gain` immediately.
    pub(crate) fn set(&mut self, gain: f32) {
        *self = Self::new(gain);
    }

    /// Moves from the current gain to `gain` over `frames` sample frames.
    #[allow(clippy::cast_precision_loss)]
    pub(crate) fn ramp_to(&mut self, gain: f32, frames: u64) {
        let gain = sanitize(gain);
        if frames == 0 {
            self.set(gain);
            return;
        }
        self.target = gain;
        // Precision loss only matters beyond 2^24 frames (minutes of audio).
        self.step = (gain - self.current) / frames as f32;
    }

    /// The gain the next frame will use.
    #[cfg(test)]
    pub(crate) fn current(&self) -> f32 {
        self.current
    }

    /// The gain the ramp ends at.
    pub(crate) fn target(&self) -> f32 {
        self.target
    }

    fn is_unity(&self) -> bool {
        self.step == 0.0 && (self.current - 1.0).abs() < f32::EPSILON
    }

    /// Returns the gain for one frame and advances the ramp.
    fn advance(&mut self) -> f32 {
        let gain = self.current;
        if self.step != 0.0 {
            let next = self.current + self.step;
            let done = (self.step > 0.0 && next >= self.target)
                || (self.step < 0.0 && next <= self.target);
            if done {
                self.current = self.target;
                self.step = 0.0;
            } else {
                self.current = next;
            }
        }
        gain
    }
}

fn sanitize(gain: f32) -> f32 {
    if gain.is_nan() { 0.0 } else { gain.max(0.0) }
}

/// Clamps a sample to `-1.0..=1.0`; NaN becomes silence.
fn clip(sample: f32) -> f32 {
    if sample.is_nan() {
        0.0
    } else {
        sample.clamp(-1.0, 1.0)
    }
}

/// Converts interleaved samples from `in_channels` to `out_channels` and applies the gain,
/// appending to `out` clamped to `-1.0..=1.0`. Mono is duplicated to every output channel;
/// downmixing to mono averages; otherwise extra input channels are dropped and missing ones
/// are silent.
pub(crate) fn remix(
    input: &[f32],
    in_channels: u8,
    out_channels: u8,
    gain: &mut GainRamp,
    out: &mut Vec<f32>,
) {
    let (inc, outc) = (usize::from(in_channels), usize::from(out_channels));
    if inc == 0 || outc == 0 {
        return;
    }
    if inc == outc && gain.is_unity() {
        out.extend(input.iter().copied().map(clip));
        return;
    }
    out.reserve(input.len() / inc * outc);
    for frame in input.chunks_exact(inc) {
        let g = gain.advance();
        if outc == 1 && inc > 1 {
            let sum: f32 = frame.iter().sum();
            out.push(clip(sum / f32::from(in_channels) * g));
            continue;
        }
        for channel in 0..outc {
            let sample = if inc == 1 {
                frame[0]
            } else {
                frame.get(channel).copied().unwrap_or(0.0)
            };
            out.push(clip(sample * g));
        }
    }
}

/// Cuts a stream of native-endian 16-bit sample bytes into chunks of a fixed sample count.
#[derive(Debug)]
pub(crate) struct Chunker {
    pending: Vec<i16>,
    chunk_samples: usize,
}

impl Chunker {
    pub(crate) fn new(chunk_samples: usize) -> Self {
        let chunk_samples = chunk_samples.max(1);
        Self {
            pending: Vec::with_capacity(chunk_samples),
            chunk_samples,
        }
    }

    /// Adds bytes (a trailing odd byte is ignored) and calls `emit` for each full chunk.
    pub(crate) fn push(&mut self, bytes: &[u8], mut emit: impl FnMut(Vec<i16>)) {
        for pair in bytes.as_chunks::<2>().0 {
            self.pending.push(i16::from_ne_bytes(*pair));
            if self.pending.len() == self.chunk_samples {
                let next = Vec::with_capacity(self.chunk_samples);
                emit(std::mem::replace(&mut self.pending, next));
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn chunker_emits_fixed_sizes() {
        let mut chunker = Chunker::new(3);
        let mut chunks = Vec::new();
        let bytes: Vec<u8> = (1i16..=8).flat_map(i16::to_ne_bytes).collect();
        chunker.push(&bytes[..5], |c| chunks.push(c));
        assert_eq!(chunks, Vec::<Vec<i16>>::new());
        chunker.push(&bytes[6..], |c| chunks.push(c));
        // The odd byte at the end of the first push was dropped, so sample 3 is missing.
        assert_eq!(chunks, vec![vec![1, 2, 4], vec![5, 6, 7]]);
    }

    fn s16(values: &[i16]) -> Vec<f32> {
        values.iter().map(|&v| f32::from(v) / 32_768.0).collect()
    }

    const LE16: PcmLayout = PcmLayout {
        bytes_per_sample: 2,
        big_endian: false,
    };
    const BE16: PcmLayout = PcmLayout {
        bytes_per_sample: 2,
        big_endian: true,
    };
    const BE24: PcmLayout = PcmLayout {
        bytes_per_sample: 3,
        big_endian: true,
    };

    #[test]
    fn s16_with_partial_frames() {
        let mut carry = Vec::new();
        let mut out = Vec::new();
        // Stereo: 4 bytes per frame. 1 frame + 3 stray bytes.
        append_pcm(&[1, 0, 2, 0, 3, 0, 4], LE16, 4, &mut carry, &mut out);
        assert_eq!(out, s16(&[1, 2]));
        assert_eq!(carry, [3, 0, 4]);
        // Completing the frame flushes the carry first.
        append_pcm(&[0, 5, 0, 6, 0], LE16, 4, &mut carry, &mut out);
        assert_eq!(out, s16(&[1, 2, 3, 4, 5, 6]));
        assert_eq!(carry, Vec::<u8>::new());
        // A chunk too short to finish the carry keeps waiting.
        append_pcm(&[0xFF], LE16, 4, &mut carry, &mut out);
        append_pcm(&[0xFF], LE16, 4, &mut carry, &mut out);
        assert_eq!(carry, [0xFF, 0xFF]);
        append_pcm(&[0, 0x80], LE16, 4, &mut carry, &mut out);
        assert_eq!(&out[6..], s16(&[-1, i16::MIN]));
    }

    #[test]
    fn s16_big_endian() {
        let mut carry = Vec::new();
        let mut out = Vec::new();
        append_pcm(
            &[0x12, 0x34, 0x80, 0x00, 0xFF],
            BE16,
            2,
            &mut carry,
            &mut out,
        );
        assert_eq!(out, s16(&[0x1234, i16::MIN]));
        assert_eq!(carry, [0xFF]);
        append_pcm(&[0xFE], BE16, 2, &mut carry, &mut out);
        assert_eq!(out, s16(&[0x1234, i16::MIN, -2]));
    }

    #[test]
    fn s24_big_endian_keeps_every_bit() {
        let mut carry = Vec::new();
        let mut out = Vec::new();
        // Stereo frames of packed 24-bit samples: full scale, minimum, then the smallest
        // steps either side of zero (below 16-bit resolution), split across two calls.
        let bytes = [
            0x7F, 0xFF, 0xFF, 0x80, 0x00, 0x00, //
            0x00, 0x00, 0x01, 0xFF, 0xFF, 0xFF,
        ];
        append_pcm(&bytes[..8], BE24, 6, &mut carry, &mut out);
        assert_eq!(carry, [0x00, 0x00]);
        append_pcm(&bytes[8..], BE24, 6, &mut carry, &mut out);
        let step = 1.0 / 8_388_608.0;
        assert_eq!(out, [1.0 - step, -1.0, step, -step]);
        assert_eq!(carry, Vec::<u8>::new());
    }

    #[test]
    fn remix_paths() {
        let unity = || GainRamp::new(1.0);
        let mut out = Vec::new();
        remix(&[0.25, -0.25, 0.5, -0.5], 2, 2, &mut unity(), &mut out);
        assert_eq!(out, [0.25, -0.25, 0.5, -0.5]);

        out.clear();
        remix(&[0.25, 0.5], 1, 2, &mut unity(), &mut out);
        assert_eq!(out, [0.25, 0.25, 0.5, 0.5]);

        out.clear();
        remix(&[0.25, 0.75, -0.25, -0.75], 2, 1, &mut unity(), &mut out);
        assert_eq!(out, [0.5, -0.5]);

        out.clear();
        remix(&[0.5, -0.5], 2, 2, &mut GainRamp::new(0.5), &mut out);
        assert_eq!(out, [0.25, -0.25]);

        out.clear();
        remix(
            &[0.1, 0.2, 0.3, 0.4, 0.5, 0.6],
            6,
            2,
            &mut unity(),
            &mut out,
        );
        assert_eq!(out, [0.1, 0.2]);

        out.clear();
        remix(&[0.7, 0.8], 2, 4, &mut unity(), &mut out);
        assert_eq!(out, [0.7, 0.8, 0.0, 0.0]);

        // Out-of-range samples and gains clip; NaN is silence.
        out.clear();
        remix(&[0.75, -0.75], 2, 2, &mut GainRamp::new(2.0), &mut out);
        assert_eq!(out, [1.0, -1.0]);
        out.clear();
        remix(&[1.5, f32::NAN], 2, 2, &mut unity(), &mut out);
        assert_eq!(out, [1.0, 0.0]);
    }

    #[test]
    fn gain_ramps_linearly_and_stops_at_target() {
        let mut gain = GainRamp::new(1.0);
        gain.ramp_to(0.0, 4);
        let mut out = Vec::new();
        remix(&[0.5; 6], 1, 1, &mut gain, &mut out);
        assert_eq!(out, [0.5, 0.375, 0.25, 0.125, 0.0, 0.0]);
        assert!(gain.current().abs() < f32::EPSILON);
        assert!(gain.target().abs() < f32::EPSILON);

        // Ramping back up continues from where the previous ramp left off.
        gain.ramp_to(0.5, 2);
        out.clear();
        remix(&[0.5; 4], 1, 1, &mut gain, &mut out);
        assert_eq!(out, [0.0, 0.125, 0.25, 0.25]);

        gain.ramp_to(f32::NAN, 0);
        assert!(gain.current().abs() < f32::EPSILON);
        gain.set(-1.0);
        assert!(gain.current().abs() < f32::EPSILON);
    }
}
