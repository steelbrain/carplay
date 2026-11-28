//! Container parsing and signal checks shared by the integration tests.
#![allow(dead_code, clippy::cast_precision_loss)]

/// One ADTS frame: header fields and the raw AAC payload after the header.
pub struct AdtsFrame<'a> {
    pub object_type: u8,
    pub sampling_index: u8,
    pub channel_config: u8,
    pub payload: &'a [u8],
}

/// Splits an ADTS stream (ISO/IEC 13818-7, 6.2) into frames.
pub fn adts_frames(data: &[u8]) -> Vec<AdtsFrame<'_>> {
    let mut frames = Vec::new();
    let mut pos = 0;
    while pos + 7 <= data.len() {
        let h = &data[pos..pos + 7];
        assert!(h[0] == 0xFF && h[1] & 0xF0 == 0xF0, "ADTS sync at {pos}");
        let protection_absent = h[1] & 1 == 1;
        let frame_len =
            (usize::from(h[3] & 0x03) << 11) | (usize::from(h[4]) << 3) | usize::from(h[5] >> 5);
        let header_len = if protection_absent { 7 } else { 9 };
        assert!(frame_len > header_len && pos + frame_len <= data.len());
        frames.push(AdtsFrame {
            object_type: (h[2] >> 6) + 1,
            sampling_index: (h[2] >> 2) & 0x0F,
            channel_config: ((h[2] & 1) << 2) | (h[3] >> 6),
            payload: &data[pos + header_len..pos + frame_len],
        });
        pos += frame_len;
    }
    frames
}

/// Splits records of a 16-bit big-endian length followed by that many bytes.
pub fn length_records(data: &[u8]) -> Vec<&[u8]> {
    let mut records = Vec::new();
    let mut pos = 0;
    while pos + 2 <= data.len() {
        let len = usize::from(u16::from_be_bytes([data[pos], data[pos + 1]]));
        records.push(&data[pos + 2..pos + 2 + len]);
        pos += 2 + len;
    }
    records
}

/// Extracts the packets of a single-stream Ogg file (RFC 3533).
pub fn ogg_packets(data: &[u8]) -> Vec<Vec<u8>> {
    let mut packets = Vec::new();
    let mut current = Vec::new();
    let mut pos = 0;
    while pos + 27 <= data.len() {
        assert_eq!(&data[pos..pos + 4], b"OggS", "Ogg page at {pos}");
        let segments = usize::from(data[pos + 26]);
        let table = &data[pos + 27..pos + 27 + segments];
        let mut body = pos + 27 + segments;
        for &lace in table {
            let lace = usize::from(lace);
            current.extend_from_slice(&data[body..body + lace]);
            body += lace;
            if lace < 255 {
                packets.push(std::mem::take(&mut current));
            }
        }
        pos = body;
    }
    packets
}

/// Frequency of the first channel from zero crossings, ignoring the first and last fifth.
pub fn estimate_frequency(samples: &[f32], channels: usize, rate: u32) -> f64 {
    let mono: Vec<f32> = samples.iter().step_by(channels).copied().collect();
    let segment = &mono[mono.len() / 5..mono.len() * 4 / 5];
    let crossings = segment
        .windows(2)
        .filter(|w| (w[0] < 0.0) != (w[1] < 0.0))
        .count();
    crossings as f64 / 2.0 / (segment.len() as f64 / f64::from(rate))
}

/// Root mean square of the samples.
pub fn rms(samples: &[f32]) -> f64 {
    let sum: f64 = samples.iter().map(|&s| f64::from(s) * f64::from(s)).sum();
    (sum / samples.len() as f64).sqrt()
}

/// A decoded BMP as rows of (r, g, b), top row first.
pub struct Bmp {
    pub width: usize,
    pub height: usize,
    pub pixels: Vec<(u8, u8, u8)>,
}

impl Bmp {
    pub fn at(&self, x: usize, y: usize) -> (u8, u8, u8) {
        self.pixels[y * self.width + x]
    }
}

/// Parses the uncompressed 24- or 32-bit BMPs SDL_SaveBMP writes.
pub fn parse_bmp(data: &[u8]) -> Option<Bmp> {
    let u32_at = |at: usize| -> Option<u32> {
        Some(u32::from_le_bytes(data.get(at..at + 4)?.try_into().ok()?))
    };
    if data.get(0..2)? != b"BM" {
        return None;
    }
    let offset = usize::try_from(u32_at(10)?).ok()?;
    let width = i32::from_le_bytes(data.get(18..22)?.try_into().ok()?);
    let height = i32::from_le_bytes(data.get(22..26)?.try_into().ok()?);
    let bpp = usize::from(u16::from_le_bytes(data.get(28..30)?.try_into().ok()?));
    if bpp != 24 && bpp != 32 {
        return None;
    }
    let (width, bottom_up, height) = (
        usize::try_from(width).ok()?,
        height > 0,
        usize::try_from(height.unsigned_abs()).ok()?,
    );
    let bytes_pp = bpp / 8;
    let row_len = (bpp * width).div_ceil(32) * 4;
    let mut pixels = Vec::with_capacity(width * height);
    for row in 0..height {
        let src_row = if bottom_up { height - 1 - row } else { row };
        let start = offset + src_row * row_len;
        let line = data.get(start..start + width * bytes_pp)?;
        pixels.extend(line.chunks_exact(bytes_pp).map(|p| (p[2], p[1], p[0])));
    }
    Some(Bmp {
        width,
        height,
        pixels,
    })
}
