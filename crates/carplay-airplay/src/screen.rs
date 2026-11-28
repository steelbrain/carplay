//! The screen stream (types 110/111): 128-byte headers, codec configuration, and encrypted
//! video frames, sans-IO.
//!
//! ```text
//! header (128 bytes, little-endian)
//!   0   u32  body size (including the 16-byte tag on encrypted frames)
//!   4   u8   opcode: 0 video frame, 1 video config, 2 keep-alive, 5 keep-alive with body
//!   6   u8   flags (0x04 encrypted, 0x08 HEVC sample description, 0x40 video paused, ...)
//!   8   u64  presentation timestamp (NTP 32.32, phone clock) on video frames
//!   16  f32  width, f32 height on video config
//! body
//! ```
//! Video frames are ChaCha20-Poly1305 sealed with the DataStream output key; the AAD is the
//! whole header and the nonce is a per-connection counter of encrypted frames.

use bytes::{Bytes, BytesMut};
use zeroize::Zeroizing;

use carplay_hap::crypto::{self, TAG_LEN, counter_nonce};

/// Header length.
pub const HEADER_LEN: usize = 128;
/// Largest body accepted (a 4K keyframe fits comfortably).
const MAX_BODY_LEN: usize = 32 * 1024 * 1024;

/// Header opcodes.
pub mod opcode {
    /// Encrypted video frame.
    pub const VIDEO_FRAME: u8 = 0;
    /// Clear codec configuration.
    pub const VIDEO_CONFIG: u8 = 1;
    /// Keep-alive.
    pub const KEEP_ALIVE: u8 = 2;
    /// Keep-alive carrying a statistics plist.
    pub const KEEP_ALIVE_WITH_BODY: u8 = 5;
}

/// Header flag: the configuration body is an ISO-BMFF sample description (HEVC).
pub const FLAG_FORMAT_DESCRIPTION: u8 = 0x08;
/// Header flag on a configuration message with no body: the phone paused the video.
pub const FLAG_PAUSED: u8 = 0x40;

/// Video codec of the stream.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Codec {
    /// H.264 / AVC.
    H264,
    /// H.265 / HEVC.
    Hevc,
}

/// A decoded screen-stream message.
#[derive(Debug, Clone, PartialEq)]
pub enum ScreenMessage {
    /// Codec configuration: an `avcC` or `hvcC` record.
    Config {
        /// Codec.
        codec: Codec,
        /// The decoder configuration record (contents of the `avcC`/`hvcC` box).
        record: Bytes,
        /// Width from the header, if present.
        width: Option<f32>,
        /// Height from the header, if present.
        height: Option<f32>,
    },
    /// A video frame: NAL units, each prefixed by a 4-byte big-endian length.
    Frame {
        /// The frame data.
        data: Bytes,
        /// Presentation timestamp (NTP 32.32 in the phone's clock).
        timestamp: u64,
    },
    /// The phone paused the video, or has not started it yet: a configuration message with
    /// no body. A new [`ScreenMessage::Config`] comes before the next frame.
    Paused {
        /// The header's flags byte.
        flags: u8,
    },
    /// Keep-alive (with or without a statistics body).
    KeepAlive,
    /// A message with an opcode this decoder does not handle.
    Other {
        /// The opcode.
        opcode: u8,
    },
}

/// Errors on the screen stream. [`ScreenError::BadConfig`] leaves the decoder usable (the
/// message was consumed); the others are fatal for the connection.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum ScreenError {
    /// A frame failed authentication.
    #[error("video frame failed authentication")]
    Decrypt,
    /// A body exceeds the size limit.
    #[error("screen message of {0} bytes is too large")]
    TooLarge(usize),
    /// An encrypted frame is shorter than its tag.
    #[error("encrypted frame shorter than its tag")]
    Truncated,
    /// A configuration body holds no recognizable decoder configuration.
    #[error("unrecognized codec configuration (header {header}, body {body_len} bytes: {body})")]
    BadConfig {
        /// The first 32 header bytes, hex.
        header: String,
        /// Body length.
        body_len: usize,
        /// The first 96 body bytes, hex.
        body: String,
    },
}

/// Incremental screen-stream decoder.
pub struct ScreenDecoder {
    key: Option<Zeroizing<[u8; 32]>>,
    counter: u64,
    buffer: BytesMut,
}

impl std::fmt::Debug for ScreenDecoder {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ScreenDecoder")
            .field("encrypted", &self.key.is_some())
            .field("counter", &self.counter)
            .finish_non_exhaustive()
    }
}

impl ScreenDecoder {
    /// A decoder for a stream whose frames are sealed with `key` (`None` for clear frames).
    pub fn new(key: Option<[u8; 32]>) -> Self {
        Self {
            key: key.map(Zeroizing::new),
            counter: 0,
            buffer: BytesMut::new(),
        }
    }

    /// Appends received bytes.
    pub fn extend(&mut self, data: &[u8]) {
        self.buffer.extend_from_slice(data);
    }

    /// The buffer received bytes go into, to read the stream straight into it instead of
    /// copying each read in with [`extend`](Self::extend).
    pub fn receive_buffer(&mut self) -> &mut BytesMut {
        &mut self.buffer
    }

    /// Decodes the next complete message.
    pub fn next_message(&mut self) -> Result<Option<ScreenMessage>, ScreenError> {
        if self.buffer.len() < HEADER_LEN {
            return Ok(None);
        }
        let body_len = usize::try_from(u32::from_le_bytes([
            self.buffer[0],
            self.buffer[1],
            self.buffer[2],
            self.buffer[3],
        ]))
        .map_err(|_| ScreenError::TooLarge(usize::MAX))?;
        if body_len > MAX_BODY_LEN {
            return Err(ScreenError::TooLarge(body_len));
        }
        if self.buffer.len() < HEADER_LEN + body_len {
            return Ok(None);
        }
        let header = self.buffer.split_to(HEADER_LEN).freeze();
        let body = self.buffer.split_to(body_len).freeze();
        let opcode = header[4];
        let flags = header[6];
        match opcode {
            opcode::VIDEO_FRAME => {
                let timestamp = u64::from_le_bytes(header_array(&header, 8));
                let data = match &self.key {
                    Some(key) => {
                        if body.len() < TAG_LEN {
                            return Err(ScreenError::Truncated);
                        }
                        let plain = crypto::open(key, &counter_nonce(self.counter), &header, &body)
                            .map_err(|_| ScreenError::Decrypt)?;
                        self.counter += 1;
                        Bytes::from(plain)
                    }
                    None => body,
                };
                Ok(Some(ScreenMessage::Frame { data, timestamp }))
            }
            // iOS sends this (flags 0x56) as the first message, before the screen has content.
            opcode::VIDEO_CONFIG if body.is_empty() => Ok(Some(ScreenMessage::Paused { flags })),
            opcode::VIDEO_CONFIG => {
                let parsed = parse_config(&body, flags).or_else(|()| {
                    // Some senders seal the configuration like a frame.
                    let key = self.key.as_ref().ok_or(())?;
                    let plain = crypto::open(key, &counter_nonce(self.counter), &header, &body)
                        .map_err(|_| ())?;
                    self.counter += 1;
                    parse_config(&Bytes::from(plain), flags)
                });
                let (codec, record) = parsed.map_err(|()| ScreenError::BadConfig {
                    header: hex_prefix(&header, 32),
                    body_len: body.len(),
                    body: hex_prefix(&body, 96),
                })?;
                let width = f32::from_le_bytes(header_array(&header, 16));
                let height = f32::from_le_bytes(header_array(&header, 20));
                let positive = |v: f32| (v.is_finite() && v > 0.0).then_some(v);
                Ok(Some(ScreenMessage::Config {
                    codec,
                    record,
                    width: positive(width),
                    height: positive(height),
                }))
            }
            opcode::KEEP_ALIVE | opcode::KEEP_ALIVE_WITH_BODY => Ok(Some(ScreenMessage::KeepAlive)),
            other => Ok(Some(ScreenMessage::Other { opcode: other })),
        }
    }
}

fn header_array<const N: usize>(header: &[u8], offset: usize) -> [u8; N] {
    let mut out = [0u8; N];
    out.copy_from_slice(&header[offset..offset + N]);
    out
}

/// Extracts the decoder configuration record from a VideoConfig body.
///
/// H.264 bodies are usually a bare `avcC` record (first byte 1); HEVC bodies are an ISO-BMFF
/// sample description containing an `hvcC` box. Either kind may be wrapped, so boxes are
/// searched for when the body is not a bare record.
fn parse_config(body: &Bytes, flags: u8) -> Result<(Codec, Bytes), ()> {
    if flags & FLAG_FORMAT_DESCRIPTION == 0
        && let Some(codec) = bare_record_codec(body)
    {
        return Ok((codec, body.clone()));
    }
    for (fourcc, codec) in [(*b"hvcC", Codec::Hevc), (*b"avcC", Codec::H264)] {
        if let Some(record) = find_box(body, fourcc) {
            return Ok((codec, record));
        }
    }
    // The flag is not reliable: a bare record may come with it set.
    bare_record_codec(body)
        .map(|codec| (codec, body.clone()))
        .ok_or(())
}

/// Recognizes a bare `avcC` or `hvcC` record by its version byte and reserved bits.
fn bare_record_codec(body: &[u8]) -> Option<Codec> {
    if body.first() != Some(&1) {
        return None;
    }
    // hvcC (ISO/IEC 14496-15 8.3.3.1): reserved bits in bytes 13 and 15-18.
    let hvcc = body.len() >= 23
        && body[13] & 0xF0 == 0xF0
        && body[15] & 0xFC == 0xFC
        && body[16] & 0xFC == 0xFC
        && body[17] & 0xF8 == 0xF8
        && body[18] & 0xF8 == 0xF8;
    // avcC (5.3.3.1): six reserved bits before lengthSizeMinusOne, three before the SPS count.
    let avcc = body.len() >= 7 && body[4] & 0xFC == 0xFC && body[5] & 0xE0 == 0xE0;
    if hvcc {
        Some(Codec::Hevc)
    } else if avcc {
        Some(Codec::H264)
    } else {
        None
    }
}

fn hex_prefix(data: &[u8], max: usize) -> String {
    use std::fmt::Write as _;
    data.iter().take(max).fold(String::new(), |mut out, b| {
        let _ = write!(out, "{b:02x}");
        out
    })
}

/// Finds a box by type anywhere in `data` and returns its payload.
fn find_box(data: &Bytes, fourcc: [u8; 4]) -> Option<Bytes> {
    let position = data.windows(4).position(|w| w == fourcc)?;
    let size_start = position.checked_sub(4)?;
    let size = usize::try_from(u32::from_be_bytes(header_array(data, size_start))).ok()?;
    let end = size_start.checked_add(size)?;
    (size >= 8 && end <= data.len()).then(|| data.slice(position + 4..end))
}

/// Builds screen-stream messages; used by the simulator and tests.
pub struct ScreenEncoder {
    key: Option<Zeroizing<[u8; 32]>>,
    counter: u64,
}

impl std::fmt::Debug for ScreenEncoder {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ScreenEncoder")
            .field("counter", &self.counter)
            .finish_non_exhaustive()
    }
}

impl ScreenEncoder {
    /// An encoder sealing frames with `key` (`None` for clear frames).
    pub fn new(key: Option<[u8; 32]>) -> Self {
        Self {
            key: key.map(Zeroizing::new),
            counter: 0,
        }
    }

    /// A VideoConfig message carrying a bare `avcC` record.
    pub fn config(&self, avcc: &[u8], width: f32, height: f32) -> Vec<u8> {
        let mut header = [0u8; HEADER_LEN];
        header[..4].copy_from_slice(&len_u32(avcc.len()).to_le_bytes());
        header[4] = opcode::VIDEO_CONFIG;
        header[6] = 0x16;
        header[16..20].copy_from_slice(&width.to_le_bytes());
        header[20..24].copy_from_slice(&height.to_le_bytes());
        let mut out = header.to_vec();
        out.extend_from_slice(avcc);
        out
    }

    /// A VideoFrame message.
    pub fn frame(&mut self, data: &[u8], timestamp: u64) -> Vec<u8> {
        let sealed_len = data.len() + if self.key.is_some() { TAG_LEN } else { 0 };
        let mut header = [0u8; HEADER_LEN];
        header[..4].copy_from_slice(&len_u32(sealed_len).to_le_bytes());
        header[4] = opcode::VIDEO_FRAME;
        header[6] = 0x06;
        header[8..16].copy_from_slice(&timestamp.to_le_bytes());
        let body = match &self.key {
            Some(key) => {
                let sealed = crypto::seal(key, &counter_nonce(self.counter), &header, data);
                self.counter += 1;
                sealed
            }
            None => data.to_vec(),
        };
        let mut out = header.to_vec();
        out.extend_from_slice(&body);
        out
    }

    /// A keep-alive message.
    pub fn keep_alive(&self) -> Vec<u8> {
        let mut header = [0u8; HEADER_LEN];
        header[4] = opcode::KEEP_ALIVE;
        header.to_vec()
    }
}

fn len_u32(len: usize) -> u32 {
    u32::try_from(len).unwrap_or(u32::MAX)
}

#[cfg(test)]
mod tests {
    use super::*;

    const AVCC: &[u8] = &[
        0x01, 0x64, 0x00, 0x1F, 0xFF, 0xE1, 0x00, 0x04, 0x67, 0x64, 0x00, 0x1F, 0x01, 0x00, 0x02,
        0x68, 0xEE,
    ];

    #[test]
    fn decodes_config_frames_and_keepalives_across_partial_reads() {
        let key = [7u8; 32];
        let mut encoder = ScreenEncoder::new(Some(key));
        let mut wire = encoder.config(AVCC, 1280.0, 720.0);
        wire.extend(encoder.frame(&[0, 0, 0, 2, 0x65, 0x88], 0x0001_0000_8000_0000));
        wire.extend(encoder.keep_alive());
        wire.extend(encoder.frame(&[0, 0, 0, 1, 0x41], 42));

        let mut decoder = ScreenDecoder::new(Some(key));
        let mut messages = Vec::new();
        for chunk in wire.chunks(50) {
            decoder.extend(chunk);
            while let Some(message) = decoder.next_message().unwrap() {
                messages.push(message);
            }
        }
        assert_eq!(
            messages,
            vec![
                ScreenMessage::Config {
                    codec: Codec::H264,
                    record: Bytes::from_static(AVCC),
                    width: Some(1280.0),
                    height: Some(720.0),
                },
                ScreenMessage::Frame {
                    data: Bytes::from_static(&[0, 0, 0, 2, 0x65, 0x88]),
                    timestamp: 0x0001_0000_8000_0000,
                },
                ScreenMessage::KeepAlive,
                ScreenMessage::Frame {
                    data: Bytes::from_static(&[0, 0, 0, 1, 0x41]),
                    timestamp: 42,
                },
            ]
        );
    }

    /// Known answers, sealed outside this crate (an RFC 8439 ChaCha20-Poly1305 checked
    /// against RFC 8439 2.8.2 and OpenSSL) from the layout
    /// of the screen stream: AAD the whole 128-byte header, body
    /// ciphertext ‖ tag, nonce `00000000 ‖ u64 LE counter` counting video frames only.
    #[test]
    fn known_answer_frames() {
        const FRAME_0_SEALED: &[u8] = &[
            0x08, 0x1a, 0x14, 0x10, 0x8b, 0xfa, 0x3b, 0xf8, 0x97, 0xa5, 0x06, 0xae, 0x39, 0x3b,
            0x97, 0xb0, 0x71, 0xd9, 0x04, 0xe6, 0x8e, 0x7e,
        ];
        const FRAME_1_SEALED: &[u8] = &[
            0x67, 0x65, 0x47, 0x8b, 0x1b, 0xbf, 0xd2, 0xb6, 0xfa, 0x34, 0x34, 0xf3, 0xf2, 0xb7,
            0x61, 0x9b, 0x56, 0x03, 0x11, 0xe5, 0x29,
        ];
        // 10 11 12 ... 2f
        let key: [u8; 32] = std::array::from_fn(|i| 0x10 + u8::try_from(i).unwrap());
        // body size, opcode, flags (0x06: encrypted, respect timestamps), timestamp
        let header = |body_size: u8, opcode: u8, flags: u8, timestamp: u64| {
            let mut header = [0u8; HEADER_LEN];
            header[0] = body_size;
            header[4] = opcode;
            header[6] = flags;
            header[8..16].copy_from_slice(&timestamp.to_le_bytes());
            header
        };
        let mut wire = header(22, 0, 0x06, 0x0001_0000_8000_0000).to_vec();
        wire.extend_from_slice(FRAME_0_SEALED);
        // A keep-alive in between uses no nonce: the second frame has counter 1.
        wire.extend_from_slice(&header(0, 2, 0, 0));
        wire.extend_from_slice(&header(21, 0, 0x06, 42));
        wire.extend_from_slice(FRAME_1_SEALED);

        let mut decoder = ScreenDecoder::new(Some(key));
        decoder.extend(&wire);
        let mut messages = Vec::new();
        while let Some(message) = decoder.next_message().unwrap() {
            messages.push(message);
        }
        assert_eq!(
            messages,
            vec![
                ScreenMessage::Frame {
                    data: Bytes::from_static(&[0, 0, 0, 2, 0x65, 0x88]),
                    timestamp: 0x0001_0000_8000_0000,
                },
                ScreenMessage::KeepAlive,
                ScreenMessage::Frame {
                    data: Bytes::from_static(&[0, 0, 0, 1, 0x41]),
                    timestamp: 42,
                },
            ]
        );

        let mut encoder = ScreenEncoder::new(Some(key));
        let mut encoded = encoder.frame(&[0, 0, 0, 2, 0x65, 0x88], 0x0001_0000_8000_0000);
        encoded.extend(encoder.keep_alive());
        encoded.extend(encoder.frame(&[0, 0, 0, 1, 0x41], 42));
        assert_eq!(encoded, wire);
    }

    #[test]
    fn header_is_authenticated() {
        let key = [7u8; 32];
        let mut encoder = ScreenEncoder::new(Some(key));
        let mut wire = encoder.frame(&[1, 2, 3], 5);
        wire[9] ^= 0x01; // tamper with the timestamp
        let mut decoder = ScreenDecoder::new(Some(key));
        decoder.extend(&wire);
        assert_eq!(decoder.next_message(), Err(ScreenError::Decrypt));
    }

    #[test]
    fn finds_hvcc_in_sample_description() {
        let mut body = vec![0, 0, 0, 0x20, b'h', b'v', b'c', b'1'];
        body.extend([0u8; 8]);
        body.extend([0, 0, 0, 12, b'h', b'v', b'c', b'C', 1, 2, 3, 4]);
        let (codec, record) = parse_config(&Bytes::from(body), FLAG_FORMAT_DESCRIPTION).unwrap();
        assert_eq!(codec, Codec::Hevc);
        assert_eq!(record.as_ref(), [1, 2, 3, 4]);
    }

    #[test]
    fn bare_records_are_recognized_with_or_without_the_flag() {
        let avcc = Bytes::from_static(&[
            1, 0x64, 0, 0x1F, 0xFF, 0xE1, 0, 4, 0x67, 0x64, 0, 0x1F, 1, 0, 4, 0x68, 0xEE, 0x3C,
            0x80,
        ]);
        for flags in [0, FLAG_FORMAT_DESCRIPTION] {
            let (codec, record) = parse_config(&avcc, flags).unwrap();
            assert_eq!(codec, Codec::H264);
            assert_eq!(record, avcc);
        }
        // An hvcC header: version 1, Main profile, reserved bits set, no arrays.
        let mut hvcc = vec![1u8, 0x01, 0x60, 0, 0, 0, 0x90, 0, 0, 0, 0, 0, 0x5D];
        hvcc.extend([0xF0, 0x00, 0xFC, 0xFD, 0xF8, 0xF8, 0, 0, 0x0F, 0]);
        let (codec, _) = parse_config(&Bytes::from(hvcc), FLAG_FORMAT_DESCRIPTION).unwrap();
        assert_eq!(codec, Codec::Hevc);
    }

    #[test]
    fn empty_config_from_ios_is_a_pause_and_decoding_continues() {
        // The first message an iPhone (iOS 27.2) sent on the screen stream.
        let mut wire = [0u8; HEADER_LEN].to_vec();
        wire[..16].copy_from_slice(&[
            0, 0, 0, 0, 0x01, 0x00, 0x56, 0x01, 0x9b, 0x93, 0x84, 0x17, 0x3e, 0xe9, 0x09, 0x00,
        ]);
        let key = [7u8; 32];
        let encoder = ScreenEncoder::new(Some(key));
        wire.extend(encoder.config(AVCC, 1280.0, 720.0));
        let mut decoder = ScreenDecoder::new(Some(key));
        decoder.extend(&wire);
        assert_eq!(
            decoder.next_message(),
            Ok(Some(ScreenMessage::Paused { flags: 0x56 }))
        );
        assert!(matches!(
            decoder.next_message(),
            Ok(Some(ScreenMessage::Config {
                codec: Codec::H264,
                ..
            }))
        ));
    }

    #[test]
    fn bad_config_is_consumed() {
        let mut wire = [0u8; HEADER_LEN].to_vec();
        wire[0] = 3;
        wire[4] = opcode::VIDEO_CONFIG;
        wire.extend([9, 9, 9]);
        wire.extend(ScreenEncoder::new(None).keep_alive());
        let mut decoder = ScreenDecoder::new(None);
        decoder.extend(&wire);
        assert!(matches!(
            decoder.next_message(),
            Err(ScreenError::BadConfig { body_len: 3, .. })
        ));
        assert_eq!(decoder.next_message(), Ok(Some(ScreenMessage::KeepAlive)));
    }

    #[test]
    fn sealed_config_is_decrypted() {
        let key = [3u8; 32];
        let avcc = [
            1u8, 0x64, 0, 0x1F, 0xFF, 0xE1, 0, 4, 0x67, 0x64, 0, 0x1F, 1, 0, 4, 0x68, 0xEE, 0x3C,
            0x80,
        ];
        // Build an encrypted frame message, then relabel it as a configuration message
        // (the opcode is part of the AAD, so seal by hand).
        let mut header = [0u8; HEADER_LEN];
        let body_len = u32::try_from(avcc.len() + TAG_LEN).unwrap();
        header[..4].copy_from_slice(&body_len.to_le_bytes());
        header[4] = opcode::VIDEO_CONFIG;
        let sealed = crypto::seal(&key, &counter_nonce(0), &header, &avcc);
        let mut wire = header.to_vec();
        wire.extend_from_slice(&sealed);
        let mut decoder = ScreenDecoder::new(Some(key));
        decoder.extend(&wire);
        match decoder.next_message().unwrap() {
            Some(ScreenMessage::Config { codec, record, .. }) => {
                assert_eq!(codec, Codec::H264);
                assert_eq!(record.as_ref(), avcc);
            }
            other => panic!("expected a config, got {other:?}"),
        }
    }

    #[test]
    fn rejects_unknown_config_and_oversized_bodies() {
        assert_eq!(parse_config(&Bytes::from_static(&[9, 9, 9]), 0), Err(()));
        let mut decoder = ScreenDecoder::new(None);
        let mut header = [0u8; HEADER_LEN];
        header[..4].copy_from_slice(&u32::MAX.to_le_bytes());
        decoder.extend(&header);
        assert!(matches!(
            decoder.next_message(),
            Err(ScreenError::TooLarge(_))
        ));
    }
}
