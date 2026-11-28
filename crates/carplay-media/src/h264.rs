//! H.264: the AVCDecoderConfigurationRecord (`avcC`) and access unit grouping.
//!
//! CarPlay sends the screen stream as an `avcC` record followed by access units of NAL units
//! with 4-byte big-endian length prefixes ("AVCC" framing). The Annex-B conversion exists for
//! test clips and tools (`ffmpeg -f h264` writes Annex-B).

use crate::MediaError;
use crate::nal;

/// NAL unit types used here (ITU-T H.264, table 7-1).
pub mod nal_type {
    /// Coded slice of a non-IDR picture.
    pub const SLICE: u8 = 1;
    /// Coded slice of an IDR picture.
    pub const IDR: u8 = 5;
    /// Supplemental enhancement information.
    pub const SEI: u8 = 6;
    /// Sequence parameter set.
    pub const SPS: u8 = 7;
    /// Picture parameter set.
    pub const PPS: u8 = 8;
    /// Access unit delimiter.
    pub const AUD: u8 = 9;
}

/// The `nal_unit_type` of an H.264 NAL unit (low 5 bits of its first byte).
pub fn nal_unit_type(nal: &[u8]) -> Option<u8> {
    nal.first().map(|header| header & 0x1F)
}

fn is_slice(kind: u8) -> bool {
    (nal_type::SLICE..=nal_type::IDR).contains(&kind)
}

/// A parsed AVCDecoderConfigurationRecord (ISO/IEC 14496-15, 5.3.3.1).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AvcDecoderConfig {
    /// `AVCProfileIndication` (profile_idc of the SPS).
    pub profile_idc: u8,
    /// `profile_compatibility` (constraint flags of the SPS).
    pub profile_compatibility: u8,
    /// `AVCLevelIndication` (level_idc of the SPS).
    pub level_idc: u8,
    /// Size in bytes of the NAL unit length prefix in access units: 1, 2 or 4.
    pub nal_length_size: u8,
    /// Sequence parameter sets (NAL units including their header byte).
    pub sps: Vec<Vec<u8>>,
    /// Picture parameter sets (NAL units including their header byte).
    pub pps: Vec<Vec<u8>>,
}

impl AvcDecoderConfig {
    /// Parses a record. Trailing extension bytes (high profiles) are ignored.
    pub fn parse(data: &[u8]) -> Result<Self, MediaError> {
        let mut r = Reader::new(data, "avcC");
        let version = r.u8("configurationVersion")?;
        if version != 1 {
            return Err(MediaError::InvalidVideo(format!(
                "avcC configurationVersion {version} (expected 1)"
            )));
        }
        let profile_idc = r.u8("AVCProfileIndication")?;
        let profile_compatibility = r.u8("profile_compatibility")?;
        let level_idc = r.u8("AVCLevelIndication")?;
        let nal_length_size = (r.u8("lengthSizeMinusOne")? & 0x03) + 1;
        if nal_length_size == 3 {
            return Err(MediaError::InvalidVideo(
                "avcC NAL length size 3 is not allowed".to_owned(),
            ));
        }
        let sps_count = r.u8("numOfSequenceParameterSets")? & 0x1F;
        let mut sps = Vec::with_capacity(usize::from(sps_count));
        for _ in 0..sps_count {
            sps.push(r.sized("sequenceParameterSet")?.to_vec());
        }
        let pps_count = r.u8("numOfPictureParameterSets")?;
        let mut pps = Vec::with_capacity(usize::from(pps_count));
        for _ in 0..pps_count {
            pps.push(r.sized("pictureParameterSet")?.to_vec());
        }
        check_sets(&sps, &pps)?;
        Ok(Self {
            profile_idc,
            profile_compatibility,
            level_idc,
            nal_length_size,
            sps,
            pps,
        })
    }

    /// Builds a record with 4-byte NAL lengths from parameter sets (NAL units with header
    /// byte, no start codes). Profile and level are copied from the first SPS.
    pub fn from_parameter_sets(sps: &[&[u8]], pps: &[&[u8]]) -> Result<Self, MediaError> {
        let sps: Vec<Vec<u8>> = sps.iter().map(|s| s.to_vec()).collect();
        let pps: Vec<Vec<u8>> = pps.iter().map(|p| p.to_vec()).collect();
        check_sets(&sps, &pps)?;
        let first = &sps[0];
        if first.len() < 4 {
            return Err(MediaError::InvalidVideo("SPS too short".to_owned()));
        }
        Ok(Self {
            profile_idc: first[1],
            profile_compatibility: first[2],
            level_idc: first[3],
            nal_length_size: 4,
            sps,
            pps,
        })
    }

    /// Serializes the record. The optional chroma/bit-depth extension for high profiles is
    /// not written; decoders (libavcodec included) take those values from the SPS.
    pub fn to_bytes(&self) -> Result<Vec<u8>, MediaError> {
        if !matches!(self.nal_length_size, 1 | 2 | 4) {
            return Err(MediaError::InvalidVideo(format!(
                "NAL length size {} (expected 1, 2 or 4)",
                self.nal_length_size
            )));
        }
        let sps_count = u8::try_from(self.sps.len())
            .ok()
            .filter(|&n| n <= 31)
            .ok_or_else(|| MediaError::InvalidVideo("more than 31 SPS".to_owned()))?;
        let pps_count = u8::try_from(self.pps.len())
            .map_err(|_| MediaError::InvalidVideo("more than 255 PPS".to_owned()))?;
        let mut out = vec![
            1,
            self.profile_idc,
            self.profile_compatibility,
            self.level_idc,
            0xFC | (self.nal_length_size - 1),
            0xE0 | sps_count,
        ];
        for set in &self.sps {
            push_sized(&mut out, set)?;
        }
        out.push(pps_count);
        for set in &self.pps {
            push_sized(&mut out, set)?;
        }
        Ok(out)
    }
}

fn check_sets(sps: &[Vec<u8>], pps: &[Vec<u8>]) -> Result<(), MediaError> {
    if sps.is_empty() || pps.is_empty() {
        return Err(MediaError::InvalidVideo(
            "H.264 config needs at least one SPS and one PPS".to_owned(),
        ));
    }
    if let Some(bad) = sps.iter().find(|s| nal_unit_type(s) != Some(nal_type::SPS)) {
        return Err(MediaError::InvalidVideo(format!(
            "SPS entry has NAL type {:?}",
            nal_unit_type(bad)
        )));
    }
    if let Some(bad) = pps.iter().find(|p| nal_unit_type(p) != Some(nal_type::PPS)) {
        return Err(MediaError::InvalidVideo(format!(
            "PPS entry has NAL type {:?}",
            nal_unit_type(bad)
        )));
    }
    Ok(())
}

/// Appends a 16-bit length and the bytes.
pub(crate) fn push_sized(out: &mut Vec<u8>, set: &[u8]) -> Result<(), MediaError> {
    let len = u16::try_from(set.len())
        .map_err(|_| MediaError::InvalidVideo("parameter set longer than 65535".to_owned()))?;
    out.extend_from_slice(&len.to_be_bytes());
    out.extend_from_slice(set);
    Ok(())
}

/// Bounds-checked reader for configuration records.
pub(crate) struct Reader<'a> {
    data: &'a [u8],
    pos: usize,
    record: &'static str,
}

impl<'a> Reader<'a> {
    pub(crate) fn new(data: &'a [u8], record: &'static str) -> Self {
        Self {
            data,
            pos: 0,
            record,
        }
    }

    pub(crate) fn take(&mut self, len: usize, what: &str) -> Result<&'a [u8], MediaError> {
        let end = self
            .pos
            .checked_add(len)
            .filter(|&end| end <= self.data.len())
            .ok_or_else(|| {
                MediaError::InvalidVideo(format!("{} truncated in {what}", self.record))
            })?;
        let slice = &self.data[self.pos..end];
        self.pos = end;
        Ok(slice)
    }

    pub(crate) fn u8(&mut self, what: &str) -> Result<u8, MediaError> {
        Ok(self.take(1, what)?[0])
    }

    pub(crate) fn u16(&mut self, what: &str) -> Result<u16, MediaError> {
        let b = self.take(2, what)?;
        Ok(u16::from_be_bytes([b[0], b[1]]))
    }

    /// A non-empty item preceded by a 16-bit length.
    pub(crate) fn sized(&mut self, what: &str) -> Result<&'a [u8], MediaError> {
        let len = usize::from(self.u16(what)?);
        if len == 0 {
            return Err(MediaError::InvalidVideo(format!(
                "{}: empty {what}",
                self.record
            )));
        }
        self.take(len, what)
    }
}

/// Whether a length-prefixed access unit contains an IDR slice.
pub fn is_keyframe(access_unit: &[u8], nal_length_size: u8) -> bool {
    nal::length_prefixed(access_unit, nal_length_size)
        .map_while(Result::ok)
        .any(|n| nal_unit_type(n) == Some(nal_type::IDR))
}

/// Groups a NAL unit sequence into access units (ITU-T H.264, 7.4.1.2.3): a new access unit
/// starts at an AUD, SPS, PPS or SEI, or at a slice with `first_mb_in_slice == 0`, once the
/// current one already has a slice.
pub fn group_access_units<'a>(nals: impl IntoIterator<Item = &'a [u8]>) -> Vec<Vec<&'a [u8]>> {
    group_by(nals, |nal| {
        let kind = nal_unit_type(nal).unwrap_or(0);
        let starts = match kind {
            nal_type::SEI | nal_type::SPS | nal_type::PPS | nal_type::AUD | 14..=18 => true,
            // first_mb_in_slice is ue(v); a leading 1 bit encodes 0.
            k if is_slice(k) => nal.get(1).is_some_and(|b| b & 0x80 != 0),
            _ => false,
        };
        (starts, is_slice(kind))
    })
}

/// Shared access unit grouping. `classify` returns (may start an access unit, is a slice).
pub(crate) fn group_by<'a>(
    nals: impl IntoIterator<Item = &'a [u8]>,
    classify: impl Fn(&[u8]) -> (bool, bool),
) -> Vec<Vec<&'a [u8]>> {
    let mut units: Vec<Vec<&'a [u8]>> = Vec::new();
    let mut current: Vec<&'a [u8]> = Vec::new();
    let mut has_slice = false;
    for nal in nals {
        let (starts, slice) = classify(nal);
        if starts && has_slice {
            units.push(std::mem::take(&mut current));
            has_slice = false;
        }
        has_slice |= slice;
        current.push(nal);
    }
    if !current.is_empty() {
        units.push(current);
    }
    units
}

/// A stream converted for the CarPlay path: a decoder configuration record plus access
/// units with 4-byte NAL lengths.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LengthPrefixedStream {
    /// The serialized configuration record (`avcC` or `hvcC`).
    pub config: Vec<u8>,
    /// Access units with 4-byte NAL lengths. Parameter sets stay in the stream, as an
    /// encoder that repeats them in-band would send them.
    pub access_units: Vec<Vec<u8>>,
}

/// Converts an H.264 Annex-B elementary stream into an `avcC` record and AVCC access units.
pub fn annexb_to_avcc(data: &[u8]) -> Result<LengthPrefixedStream, MediaError> {
    let nals: Vec<&[u8]> = nal::annexb(data).collect();
    let first_of = |kind| {
        nals.iter()
            .copied()
            .filter(move |n| nal_unit_type(n) == Some(kind))
            .take(1)
            .collect::<Vec<_>>()
    };
    let config =
        AvcDecoderConfig::from_parameter_sets(&first_of(nal_type::SPS), &first_of(nal_type::PPS))?;
    let access_units: Vec<Vec<u8>> = group_access_units(nals.iter().copied())
        .into_iter()
        .filter(|au| au.iter().any(|n| nal_unit_type(n).is_some_and(is_slice)))
        .map(nal::to_length_prefixed)
        .collect();
    if access_units.is_empty() {
        return Err(MediaError::InvalidVideo(
            "Annex-B stream has no slices".to_owned(),
        ));
    }
    Ok(LengthPrefixedStream {
        config: config.to_bytes()?,
        access_units,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    // Baseline 3.0 SPS/PPS as produced by x264 (contents only matter for profile/level).
    const SPS: &[u8] = &[0x67, 0x42, 0xC0, 0x1E, 0xDA, 0x02, 0x80, 0xBF, 0xE5, 0x84];
    const PPS: &[u8] = &[0x68, 0xCE, 0x3C, 0x80];

    fn sample_avcc() -> Vec<u8> {
        let mut v = vec![0x01, 0x42, 0xC0, 0x1E, 0xFF, 0xE1];
        v.extend_from_slice(&u16::try_from(SPS.len()).unwrap().to_be_bytes());
        v.extend_from_slice(SPS);
        v.push(0x01);
        v.extend_from_slice(&u16::try_from(PPS.len()).unwrap().to_be_bytes());
        v.extend_from_slice(PPS);
        v
    }

    #[test]
    fn parse_avcc_record() {
        let cfg = AvcDecoderConfig::parse(&sample_avcc()).unwrap();
        assert_eq!(cfg.profile_idc, 0x42);
        assert_eq!(cfg.profile_compatibility, 0xC0);
        assert_eq!(cfg.level_idc, 0x1E);
        assert_eq!(cfg.nal_length_size, 4);
        assert_eq!(cfg.sps, vec![SPS.to_vec()]);
        assert_eq!(cfg.pps, vec![PPS.to_vec()]);
        assert_eq!(cfg.to_bytes().unwrap(), sample_avcc());
    }

    #[test]
    fn parse_ignores_high_profile_extension() {
        let mut data = sample_avcc();
        data.extend_from_slice(&[0xFD, 0xF8, 0xF8, 0x00]);
        assert!(AvcDecoderConfig::parse(&data).is_ok());
    }

    #[test]
    fn parse_rejects_malformed_records() {
        let good = sample_avcc();
        assert!(AvcDecoderConfig::parse(&[]).is_err());
        let mut bad_version = good.clone();
        bad_version[0] = 0;
        assert!(AvcDecoderConfig::parse(&bad_version).is_err());
        for len in 0..good.len() {
            assert!(
                AvcDecoderConfig::parse(&good[..len]).is_err(),
                "truncated to {len} bytes"
            );
        }
        let mut length_three = good.clone();
        length_three[4] = 0xFE;
        assert!(AvcDecoderConfig::parse(&length_three).is_err());
        let mut swapped = good;
        swapped[8] = 0x68; // SPS entry with a PPS header
        assert!(AvcDecoderConfig::parse(&swapped).is_err());
    }

    #[test]
    fn build_from_parameter_sets() {
        let cfg = AvcDecoderConfig::from_parameter_sets(&[SPS], &[PPS]).unwrap();
        assert_eq!(cfg.to_bytes().unwrap(), sample_avcc());
        assert!(AvcDecoderConfig::from_parameter_sets(&[], &[PPS]).is_err());
        assert!(AvcDecoderConfig::from_parameter_sets(&[SPS], &[]).is_err());
        assert!(AvcDecoderConfig::from_parameter_sets(&[PPS], &[SPS]).is_err());
    }

    #[test]
    fn keyframe_detection() {
        assert!(is_keyframe(&[0, 0, 0, 2, 0x65, 0xAA, 0, 0, 0, 1, 0x41], 4));
        assert!(!is_keyframe(&[0, 2, 0x41, 0x01], 2));
    }

    #[test]
    fn access_unit_grouping() {
        let aud: &[u8] = &[0x09, 0xF0];
        let idr0: &[u8] = &[0x65, 0x88]; // first_mb_in_slice == 0
        let idr1: &[u8] = &[0x65, 0x40]; // first_mb_in_slice != 0 (second slice)
        let p0: &[u8] = &[0x41, 0x9A];
        let p1: &[u8] = &[0x41, 0x9B];
        let units = group_access_units([SPS, PPS, idr0, idr1, p0, p1]);
        assert_eq!(units, vec![vec![SPS, PPS, idr0, idr1], vec![p0], vec![p1]]);

        let with_aud = group_access_units([aud, SPS, PPS, idr0, aud, p0, aud, p1]);
        assert_eq!(
            with_aud,
            vec![vec![aud, SPS, PPS, idr0], vec![aud, p0], vec![aud, p1]]
        );
    }

    #[test]
    fn annexb_conversion() {
        let mut data = Vec::new();
        for nal in [SPS, PPS, &[0x65, 0x88, 0x01][..], &[0x41, 0x9A, 0x02][..]] {
            data.extend_from_slice(&[0, 0, 0, 1]);
            data.extend_from_slice(nal);
        }
        let stream = annexb_to_avcc(&data).unwrap();
        assert_eq!(stream.config, sample_avcc());
        assert_eq!(stream.access_units.len(), 2);
        assert!(is_keyframe(&stream.access_units[0], 4));
        assert_eq!(
            nal::validate_length_prefixed(&stream.access_units[0], 4).unwrap(),
            3
        );
        assert_eq!(stream.access_units[1], [0, 0, 0, 3, 0x41, 0x9A, 0x02]);

        assert!(annexb_to_avcc(&[0, 0, 1, 0x65, 0x88]).is_err());
    }
}
