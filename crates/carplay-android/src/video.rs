//! The screen stream in the form Android's `MediaCodec` takes: codec-specific data as
//! Annex-B parameter sets, and access units with start codes instead of length prefixes.
//!
//! CarPlay sends an `avcC` / `hvcC` record, then access units of NAL units with big-endian
//! length prefixes (the record gives the prefix size, 4 in practice). `MediaCodec` wants
//! `csd-0` (H.264: the SPS; HEVC: VPS, SPS and PPS) and `csd-1` (H.264: the PPS), each NAL
//! unit behind a `00 00 00 01` start code, and the same start codes in every access unit.

use bytes::{Bytes, BytesMut};
use carplay_airplay::screen::Codec;
use carplay_media::MediaError;
use carplay_media::h264::AvcDecoderConfig;
use carplay_media::hevc::HevcDecoderConfig;
use carplay_media::nal;

/// The Annex-B start code.
pub const START_CODE: [u8; 4] = [0, 0, 0, 1];

/// A decoder configuration for `MediaCodec`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DecoderConfig {
    /// `MediaFormat` MIME type.
    pub mime: &'static str,
    /// `csd-0`.
    pub csd0: Vec<u8>,
    /// `csd-1` (H.264 only).
    pub csd1: Option<Vec<u8>>,
    /// Length prefix size of the access units that follow.
    pub nal_length_size: u8,
}

impl DecoderConfig {
    /// Converts a configuration record.
    pub fn from_record(codec: Codec, record: &[u8]) -> Result<Self, MediaError> {
        match codec {
            Codec::H264 => {
                let avcc = AvcDecoderConfig::parse(record)?;
                if avcc.sps.is_empty() || avcc.pps.is_empty() {
                    return Err(MediaError::InvalidVideo(
                        "avcC without SPS or PPS".to_owned(),
                    ));
                }
                Ok(Self {
                    mime: "video/avc",
                    csd0: annexb(avcc.sps.iter().map(Vec::as_slice)),
                    csd1: Some(annexb(avcc.pps.iter().map(Vec::as_slice))),
                    nal_length_size: avcc.nal_length_size,
                })
            }
            Codec::Hevc => {
                let hvcc = HevcDecoderConfig::parse(record)?;
                if hvcc.vps.is_empty() || hvcc.sps.is_empty() || hvcc.pps.is_empty() {
                    return Err(MediaError::InvalidVideo(
                        "hvcC without VPS, SPS or PPS".to_owned(),
                    ));
                }
                let all = hvcc.vps.iter().chain(&hvcc.sps).chain(&hvcc.pps);
                Ok(Self {
                    mime: "video/hevc",
                    csd0: annexb(all.map(Vec::as_slice)),
                    csd1: None,
                    nal_length_size: hvcc.nal_length_size,
                })
            }
        }
    }
}

/// NAL units behind start codes.
fn annexb<'a>(nals: impl Iterator<Item = &'a [u8]>) -> Vec<u8> {
    let mut out = Vec::new();
    for nal in nals {
        out.extend_from_slice(&START_CODE);
        out.extend_from_slice(nal);
    }
    out
}

/// Converts a length-prefixed access unit to Annex-B. With 4-byte prefixes the size does not
/// change, so each prefix becomes a start code in place: without a copy when `data` is the
/// only handle on its buffer (a decrypted frame is). Other sizes are rebuilt.
pub fn access_unit_to_annexb(data: Bytes, nal_length_size: u8) -> Result<Bytes, MediaError> {
    if nal_length_size == 4 {
        nal::validate_length_prefixed(&data, 4)?;
        let mut out = BytesMut::from(data);
        let mut at = 0;
        while at + 4 <= out.len() {
            let len = u32::from_be_bytes([out[at], out[at + 1], out[at + 2], out[at + 3]]);
            out[at..at + 4].copy_from_slice(&START_CODE);
            at += 4 + usize::try_from(len).unwrap_or(usize::MAX);
        }
        return Ok(out.freeze());
    }
    let mut out = Vec::with_capacity(data.len() + 16);
    for unit in nal::length_prefixed(&data, nal_length_size) {
        out.extend_from_slice(&START_CODE);
        out.extend_from_slice(unit?);
    }
    Ok(out.into())
}

/// A presentation time in microseconds from an NTP 32.32 timestamp.
pub fn ntp_to_micros(timestamp: u64) -> i64 {
    let seconds = timestamp >> 32;
    let fraction = timestamp & 0xFFFF_FFFF;
    let micros = seconds * 1_000_000 + ((fraction * 1_000_000) >> 32);
    i64::try_from(micros).unwrap_or(i64::MAX)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The record the simulated phone sends: one SPS, one PPS, 4-byte lengths.
    const AVCC: [u8; 19] = [
        1, 0x64, 0, 0x1f, 0xff, 0xe1, 0, 4, 0x67, 0x64, 0, 0x1f, 1, 0, 4, 0x68, 0xee, 0x3c, 0x80,
    ];

    #[test]
    fn avcc_becomes_sps_and_pps() {
        let config = DecoderConfig::from_record(Codec::H264, &AVCC).unwrap();
        assert_eq!(config.mime, "video/avc");
        assert_eq!(config.nal_length_size, 4);
        assert_eq!(config.csd0, [0, 0, 0, 1, 0x67, 0x64, 0, 0x1f]);
        assert_eq!(config.csd1.unwrap(), [0, 0, 0, 1, 0x68, 0xee, 0x3c, 0x80]);
    }

    #[test]
    fn hvcc_becomes_one_csd() {
        let vps = [0x40u8, 0x01, 0x0c];
        // NAL header, then enough bytes for the general profile, tier and level.
        let sps = [
            0x42u8, 0x01, 0x01, 0x01, 0x60, 0, 0, 0, 0x90, 0, 0, 0, 0, 0, 0x5d, 0xa0,
        ];
        let pps = [0x44u8, 0x01, 0xc1];
        let record = HevcDecoderConfig::from_parameter_sets(&[&vps[..]], &[&sps[..]], &[&pps[..]])
            .unwrap()
            .to_bytes()
            .unwrap();
        let config = DecoderConfig::from_record(Codec::Hevc, &record).unwrap();
        assert_eq!(config.mime, "video/hevc");
        assert_eq!(config.nal_length_size, 4);
        let mut expected = vec![0, 0, 0, 1];
        expected.extend_from_slice(&vps);
        expected.extend_from_slice(&START_CODE);
        expected.extend_from_slice(&sps);
        expected.extend_from_slice(&START_CODE);
        expected.extend_from_slice(&pps);
        assert_eq!(config.csd0, expected);
        assert!(config.csd1.is_none());
    }

    #[test]
    fn rejects_garbage_records() {
        assert!(DecoderConfig::from_record(Codec::H264, &[]).is_err());
        assert!(DecoderConfig::from_record(Codec::H264, &[2, 0, 0, 0]).is_err());
        assert!(DecoderConfig::from_record(Codec::Hevc, &AVCC).is_err());
    }

    #[test]
    fn four_byte_prefixes_become_start_codes_in_place() {
        let frame = [
            0u8, 0, 0, 2, 0x09, 0xf0, 0, 0, 0, 5, 0x65, 0x88, 0x84, 0x00, 0x33,
        ];
        let annexb = [
            0u8, 0, 0, 1, 0x09, 0xf0, 0, 0, 0, 1, 0x65, 0x88, 0x84, 0x00, 0x33,
        ];
        // A frame that owns its buffer, as a decrypted one does (a Vec with spare capacity:
        // the tag was cut off), is converted where it lies.
        let mut owned = Vec::with_capacity(frame.len() + 16);
        owned.extend_from_slice(&frame);
        let owned = Bytes::from(owned);
        let at = owned.as_ptr();
        let out = access_unit_to_annexb(owned, 4).unwrap();
        assert_eq!(out, annexb[..]);
        assert_eq!(out.as_ptr(), at);
        // One that shares its buffer is copied first, and the other handle keeps its bytes.
        let shared = Bytes::copy_from_slice(&frame);
        let out = access_unit_to_annexb(shared.clone(), 4).unwrap();
        assert_eq!(out, annexb[..]);
        assert_eq!(shared, frame[..]);
        // Truncated units are rejected rather than passed to the decoder.
        let truncated = Bytes::copy_from_slice(&frame[..frame.len() - 1]);
        assert!(access_unit_to_annexb(truncated, 4).is_err());
        assert!(access_unit_to_annexb(Bytes::from_static(&[0, 0, 0, 0]), 4).is_err());
    }

    #[test]
    fn other_prefix_sizes_are_rebuilt() {
        let frame = Bytes::from_static(&[0u8, 2, 0x09, 0xf0, 0, 1, 0x65]);
        let out = access_unit_to_annexb(frame.clone(), 2).unwrap();
        assert_eq!(out, [0u8, 0, 0, 1, 0x09, 0xf0, 0, 0, 0, 1, 0x65][..]);
        assert!(access_unit_to_annexb(frame, 3).is_err());
    }

    #[test]
    fn ntp_timestamps_become_micros() {
        assert_eq!(ntp_to_micros(0), 0);
        assert_eq!(ntp_to_micros(3 << 32), 3_000_000);
        assert_eq!(ntp_to_micros((1 << 32) | 0x8000_0000), 1_500_000);
    }
}
