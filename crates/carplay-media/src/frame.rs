//! Views of decoded frames, borrowed from the decoder.

/// Pixel layout of a decoded picture (8-bit, chroma subsampled 2x2).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum PixelFormat {
    /// Three planes: Y, U (Cb), V (Cr).
    Yuv420p,
    /// Two planes: Y, then U and V interleaved.
    Nv12,
}

/// YUV to RGB matrix signalled in the stream.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ColorSpace {
    /// Not signalled; SDL picks BT.601 below 720 lines and BT.709 above.
    Unspecified,
    /// ITU-R BT.601.
    Bt601,
    /// ITU-R BT.709.
    Bt709,
}

/// A decoded picture. Plane `i` has rows of `strides[i]` bytes; chroma planes have
/// `(height + 1) / 2` rows. Unused planes (the third for NV12) are empty.
#[derive(Debug, Clone, Copy)]
pub struct VideoFrameView<'a> {
    /// Visible width in pixels (cropping already applied).
    pub width: u32,
    /// Visible height in pixels.
    pub height: u32,
    /// Plane layout.
    pub format: PixelFormat,
    /// `true` for full-range (0-255) samples, `false` for limited range (16-235).
    pub full_range: bool,
    /// Color matrix.
    pub color_space: ColorSpace,
    /// Plane data; each slice ends at the last visible byte of its last row.
    pub planes: [&'a [u8]; 3],
    /// Bytes per row of each plane.
    pub strides: [usize; 3],
}

impl VideoFrameView<'_> {
    /// Width in bytes of one row of plane `plane` (0, 1 or 2) and its row count.
    pub fn plane_size(&self, plane: usize) -> (usize, usize) {
        plane_size(self.format, self.width, self.height, plane)
    }

    /// Luma sample at `(x, y)`, if inside the picture.
    pub fn luma(&self, x: u32, y: u32) -> Option<u8> {
        if x >= self.width || y >= self.height {
            return None;
        }
        self.planes[0]
            .get(y as usize * self.strides[0] + x as usize)
            .copied()
    }
}

/// Row width in bytes and row count of a plane; `(0, 0)` for planes the format lacks.
pub(crate) fn plane_size(
    format: PixelFormat,
    width: u32,
    height: u32,
    plane: usize,
) -> (usize, usize) {
    let (w, h) = (width as usize, height as usize);
    let (cw, ch) = (w.div_ceil(2), h.div_ceil(2));
    match (format, plane) {
        (_, 0) => (w, h),
        (PixelFormat::Yuv420p, 1 | 2) => (cw, ch),
        (PixelFormat::Nv12, 1) => (cw * 2, ch),
        _ => (0, 0),
    }
}

/// Sample encoding of a decoded audio frame (native endian).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) enum SampleFormat {
    S16,
    S32,
    F32,
    F64,
}

impl SampleFormat {
    pub(crate) fn bytes(self) -> usize {
        match self {
            Self::S16 => 2,
            Self::S32 | Self::F32 => 4,
            Self::F64 => 8,
        }
    }
}

/// A decoded audio frame. Interleaved frames use only `planes[0]`; planar frames have one
/// plane per channel. Every used plane holds exactly the frame's samples.
#[derive(Debug, Clone, Copy)]
pub(crate) struct AudioFrameView<'a> {
    pub(crate) sample_rate: u32,
    pub(crate) channels: u8,
    pub(crate) samples: usize,
    pub(crate) format: SampleFormat,
    pub(crate) planar: bool,
    pub(crate) planes: [&'a [u8]; 8],
}

impl AudioFrameView<'_> {
    /// Appends the frame to `out` as interleaved floats in `-1.0..=1.0` (integers scaled).
    /// Samples a plane is too short to hold are silent.
    pub(crate) fn append_to(&self, out: &mut Vec<f32>) {
        let channels = usize::from(self.channels);
        let start = out.len();
        out.resize(start + self.samples * channels, 0.0);
        let out = &mut out[start..];
        if self.planar {
            for (channel, plane) in self.planes.iter().enumerate().take(channels) {
                convert(self.format, plane, out, channel, channels);
            }
        } else {
            convert(self.format, self.planes[0], out, 0, 1);
        }
    }
}

/// Converts the native-endian samples in `bytes` to floats in `-1.0..=1.0` (floats pass
/// through) into slot `slot` of each run of `stride` slots of `out`, as many as both hold.
#[allow(clippy::cast_possible_truncation)]
fn convert(format: SampleFormat, bytes: &[u8], out: &mut [f32], slot: usize, stride: usize) {
    let out = out.chunks_exact_mut(stride);
    match format {
        SampleFormat::S16 => convert_each(bytes, out, slot, |raw| {
            f32::from(i16::from_ne_bytes(raw)) / 32_768.0
        }),
        SampleFormat::S32 => convert_each(bytes, out, slot, |raw| {
            (f64::from(i32::from_ne_bytes(raw)) / 2_147_483_648.0) as f32
        }),
        SampleFormat::F32 => convert_each(bytes, out, slot, f32::from_ne_bytes),
        SampleFormat::F64 => convert_each(bytes, out, slot, |raw| f64::from_ne_bytes(raw) as f32),
    }
}

/// [`convert`] for one sample format: matched once per plane, not once per sample.
fn convert_each<const N: usize>(
    bytes: &[u8],
    out: std::slice::ChunksExactMut<'_, f32>,
    slot: usize,
    decode: impl Fn([u8; N]) -> f32,
) {
    for (run, raw) in out.zip(bytes.as_chunks::<N>().0) {
        run[slot] = decode(*raw);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn plane_sizes() {
        assert_eq!(plane_size(PixelFormat::Yuv420p, 801, 481, 0), (801, 481));
        assert_eq!(plane_size(PixelFormat::Yuv420p, 801, 481, 2), (401, 241));
        assert_eq!(plane_size(PixelFormat::Nv12, 800, 480, 1), (800, 240));
        assert_eq!(plane_size(PixelFormat::Nv12, 800, 480, 2), (0, 0));
    }

    #[test]
    fn sample_decoding() {
        let decode = |format, bytes: &[u8]| {
            let mut sample = [9.0];
            convert(format, bytes, &mut sample, 0, 1);
            sample[0]
        };
        assert!((decode(SampleFormat::S16, &i16::MIN.to_ne_bytes()) + 1.0).abs() < 1e-6);
        assert!((decode(SampleFormat::S32, &(1i32 << 30).to_ne_bytes()) - 0.5).abs() < 1e-6);
        assert!((decode(SampleFormat::F32, &0.25f32.to_ne_bytes()) - 0.25).abs() < 1e-6);
        assert!((decode(SampleFormat::F64, &(-0.5f64).to_ne_bytes()) + 0.5).abs() < 1e-6);
        // Too few bytes for a sample: the slot is left alone.
        assert!((decode(SampleFormat::F32, &[0, 0]) - 9.0).abs() < f32::EPSILON);
    }

    #[test]
    fn planar_and_interleaved_access() {
        let left = [16_384i16, -32_768];
        let right = [-16_384i16, 8_192];
        let l_bytes: Vec<u8> = left.iter().flat_map(|s| s.to_ne_bytes()).collect();
        let r_bytes: Vec<u8> = right.iter().flat_map(|s| s.to_ne_bytes()).collect();
        let mut planes: [&[u8]; 8] = [&[]; 8];
        planes[0] = &l_bytes;
        planes[1] = &r_bytes;
        let planar = AudioFrameView {
            sample_rate: 48_000,
            channels: 2,
            samples: 2,
            format: SampleFormat::S16,
            planar: true,
            planes,
        };
        // Appended after what `out` holds, interleaved.
        let mut out = vec![9.0];
        planar.append_to(&mut out);
        assert_eq!(out, [9.0, 0.5, -0.5, -1.0, 0.25]);

        let inter: Vec<u8> = [left[0], right[0], left[1], right[1]]
            .iter()
            .flat_map(|s| s.to_ne_bytes())
            .collect();
        let mut planes: [&[u8]; 8] = [&[]; 8];
        planes[0] = &inter;
        let interleaved = AudioFrameView {
            planar: false,
            planes,
            ..planar
        };
        let mut out = Vec::new();
        interleaved.append_to(&mut out);
        assert_eq!(out, [0.5, -0.5, -1.0, 0.25]);
        // Samples a plane lacks are silent rather than panicking.
        let short = AudioFrameView {
            samples: 3,
            ..interleaved
        };
        out.clear();
        short.append_to(&mut out);
        assert_eq!(out, [0.5, -0.5, -1.0, 0.25, 0.0, 0.0]);
    }

    /// `append_to` gives exactly what reading each sample on its own gives, the way frames
    /// were converted before: every format, layout and channel count, short planes included.
    #[test]
    fn append_matches_sample_by_sample_reads() {
        #[allow(clippy::cast_possible_truncation)]
        fn decode_sample(format: SampleFormat, bytes: &[u8]) -> f32 {
            let value = match format {
                SampleFormat::S16 => bytes
                    .try_into()
                    .map(|raw| f32::from(i16::from_ne_bytes(raw)) / 32_768.0),
                SampleFormat::S32 => bytes
                    .try_into()
                    .map(|raw| (f64::from(i32::from_ne_bytes(raw)) / 2_147_483_648.0) as f32),
                SampleFormat::F32 => bytes.try_into().map(f32::from_ne_bytes),
                SampleFormat::F64 => bytes.try_into().map(|raw| f64::from_ne_bytes(raw) as f32),
            };
            value.unwrap_or(0.0)
        }
        fn one_by_one(frame: &AudioFrameView<'_>, out: &mut Vec<f32>) {
            let bps = frame.format.bytes();
            for index in 0..frame.samples {
                for channel in 0..usize::from(frame.channels) {
                    let (plane, offset) = if frame.planar {
                        (
                            frame.planes.get(channel).copied().unwrap_or_default(),
                            index * bps,
                        )
                    } else {
                        let offset = (index * usize::from(frame.channels) + channel) * bps;
                        (frame.planes[0], offset)
                    };
                    let sample = plane
                        .get(offset..offset + bps)
                        .map_or(0.0, |bytes| decode_sample(frame.format, bytes));
                    out.push(sample);
                }
            }
        }
        // Bytes that make every format's values vary in sign and size.
        let bytes: Vec<u8> = (0u32..8 * 64 * 8)
            .map(|i| (i.wrapping_mul(2_654_435_761) >> 13).to_le_bytes()[0])
            .collect();
        let formats = [
            SampleFormat::S16,
            SampleFormat::S32,
            SampleFormat::F32,
            SampleFormat::F64,
        ];
        for format in formats {
            for planar in [false, true] {
                for channels in 1..=8u8 {
                    for samples in [0usize, 1, 7, 64] {
                        // Full planes, then planes a few samples short.
                        for missing in [0usize, 3] {
                            let per_plane = if planar {
                                samples
                            } else {
                                samples * usize::from(channels)
                            };
                            let len = per_plane.saturating_sub(missing) * format.bytes();
                            let mut planes: [&[u8]; 8] = [&[]; 8];
                            let used = if planar { usize::from(channels) } else { 1 };
                            for (plane, slot) in planes.iter_mut().enumerate().take(used) {
                                *slot = &bytes[plane * 64 * 8..][..len];
                            }
                            let frame = AudioFrameView {
                                sample_rate: 48_000,
                                channels,
                                samples,
                                format,
                                planar,
                                planes,
                            };
                            let (mut expected, mut got) = (vec![0.5], vec![0.5]);
                            one_by_one(&frame, &mut expected);
                            frame.append_to(&mut got);
                            let bits =
                                |v: &[f32]| v.iter().map(|s| s.to_bits()).collect::<Vec<_>>();
                            assert_eq!(
                                bits(&got),
                                bits(&expected),
                                "{format:?} planar={planar} {channels} ch {samples} samples"
                            );
                        }
                    }
                }
            }
        }
    }
}
