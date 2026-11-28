//! HEVC (H.265): the HEVCDecoderConfigurationRecord (`hvcC`) and access unit grouping.
//!
//! Framing on the CarPlay path matches H.264: an `hvcC` record, then access units of NAL units
//! with big-endian length prefixes (size from the record).

use crate::MediaError;
use crate::h264::{LengthPrefixedStream, Reader, group_by, push_sized};
use crate::nal;

/// NAL unit types used here (ITU-T H.265, table 7-1).
pub mod nal_type {
    /// First IRAP type (BLA_W_LP).
    pub const BLA_W_LP: u8 = 16;
    /// IDR picture with leading pictures.
    pub const IDR_W_RADL: u8 = 19;
    /// IDR picture without leading pictures.
    pub const IDR_N_LP: u8 = 20;
    /// Clean random access picture.
    pub const CRA: u8 = 21;
    /// Last type reserved for IRAP pictures.
    pub const RSV_IRAP_23: u8 = 23;
    /// Video parameter set.
    pub const VPS: u8 = 32;
    /// Sequence parameter set.
    pub const SPS: u8 = 33;
    /// Picture parameter set.
    pub const PPS: u8 = 34;
    /// Access unit delimiter.
    pub const AUD: u8 = 35;
    /// Prefix SEI.
    pub const PREFIX_SEI: u8 = 39;
}

/// The `nal_unit_type` of an HEVC NAL unit (bits 1-6 of its first byte).
pub fn nal_unit_type(nal: &[u8]) -> Option<u8> {
    nal.first().map(|header| (header >> 1) & 0x3F)
}

fn is_vcl(kind: u8) -> bool {
    kind < 32
}

/// A parsed HEVCDecoderConfigurationRecord (ISO/IEC 14496-15, 8.3.3.1). Only VPS, SPS and
/// PPS arrays are kept; other arrays (SEI) are skipped.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HevcDecoderConfig {
    /// General profile, tier and level as coded in the SPS: profile space / tier / profile
    /// idc (1 byte), compatibility flags (4), constraint indicator flags (6), level idc (1).
    pub general_profile_tier_level: [u8; 12],
    /// `chroma_format_idc` (1 = 4:2:0).
    pub chroma_format_idc: u8,
    /// Luma bit depth minus 8.
    pub bit_depth_luma_minus8: u8,
    /// Chroma bit depth minus 8.
    pub bit_depth_chroma_minus8: u8,
    /// `numTemporalLayers`.
    pub num_temporal_layers: u8,
    /// `temporalIdNested`.
    pub temporal_id_nested: bool,
    /// Size in bytes of the NAL unit length prefix in access units: 1, 2 or 4.
    pub nal_length_size: u8,
    /// Video parameter sets (NAL units including their 2-byte header).
    pub vps: Vec<Vec<u8>>,
    /// Sequence parameter sets.
    pub sps: Vec<Vec<u8>>,
    /// Picture parameter sets.
    pub pps: Vec<Vec<u8>>,
}

impl HevcDecoderConfig {
    /// `general_profile_idc`.
    pub fn profile_idc(&self) -> u8 {
        self.general_profile_tier_level[0] & 0x1F
    }

    /// `general_level_idc` (30 times the level number).
    pub fn level_idc(&self) -> u8 {
        self.general_profile_tier_level[11]
    }

    /// Parses a record.
    pub fn parse(data: &[u8]) -> Result<Self, MediaError> {
        let mut r = Reader::new(data, "hvcC");
        let version = r.u8("configurationVersion")?;
        if version != 1 {
            return Err(MediaError::InvalidVideo(format!(
                "hvcC configurationVersion {version} (expected 1)"
            )));
        }
        let mut general_profile_tier_level = [0u8; 12];
        general_profile_tier_level.copy_from_slice(r.take(12, "general profile")?);
        r.u16("min_spatial_segmentation_idc")?;
        r.u8("parallelismType")?;
        let chroma_format_idc = r.u8("chromaFormat")? & 0x03;
        let bit_depth_luma_minus8 = r.u8("bitDepthLumaMinus8")? & 0x07;
        let bit_depth_chroma_minus8 = r.u8("bitDepthChromaMinus8")? & 0x07;
        r.u16("avgFrameRate")?;
        let flags = r.u8("lengthSizeMinusOne")?;
        let nal_length_size = (flags & 0x03) + 1;
        if nal_length_size == 3 {
            return Err(MediaError::InvalidVideo(
                "hvcC NAL length size 3 is not allowed".to_owned(),
            ));
        }
        let arrays = r.u8("numOfArrays")?;
        let (mut vps, mut sps, mut pps) = (Vec::new(), Vec::new(), Vec::new());
        for _ in 0..arrays {
            let kind = r.u8("NAL_unit_type")? & 0x3F;
            let count = r.u16("numNalus")?;
            for _ in 0..count {
                let unit = r.sized("nalUnit")?;
                match kind {
                    nal_type::VPS => vps.push(unit.to_vec()),
                    nal_type::SPS => sps.push(unit.to_vec()),
                    nal_type::PPS => pps.push(unit.to_vec()),
                    _ => {}
                }
            }
        }
        check_sets(&vps, &sps, &pps)?;
        Ok(Self {
            general_profile_tier_level,
            chroma_format_idc,
            bit_depth_luma_minus8,
            bit_depth_chroma_minus8,
            num_temporal_layers: (flags >> 3) & 0x07,
            temporal_id_nested: flags & 0x04 != 0,
            nal_length_size,
            vps,
            sps,
            pps,
        })
    }

    /// Builds a record with 4-byte NAL lengths from parameter sets (NAL units with their
    /// header, no start codes). Profile, tier, level and temporal layering come from the
    /// first SPS; chroma format and bit depths are written as 4:2:0 8-bit (decoders take the
    /// real values from the SPS).
    pub fn from_parameter_sets(
        vps: &[&[u8]],
        sps: &[&[u8]],
        pps: &[&[u8]],
    ) -> Result<Self, MediaError> {
        let vps: Vec<Vec<u8>> = vps.iter().map(|s| s.to_vec()).collect();
        let sps: Vec<Vec<u8>> = sps.iter().map(|s| s.to_vec()).collect();
        let pps: Vec<Vec<u8>> = pps.iter().map(|s| s.to_vec()).collect();
        check_sets(&vps, &sps, &pps)?;
        // 2-byte NAL header, then vps_id(4) max_sub_layers_minus1(3) temporal_id_nesting(1),
        // then profile_tier_level, whose general part is 12 whole bytes.
        let rbsp = nal::unescape_rbsp(&sps[0]);
        let Some(ptl) = rbsp.get(3..15) else {
            return Err(MediaError::InvalidVideo("SPS too short".to_owned()));
        };
        let mut general_profile_tier_level = [0u8; 12];
        general_profile_tier_level.copy_from_slice(ptl);
        Ok(Self {
            general_profile_tier_level,
            chroma_format_idc: 1,
            bit_depth_luma_minus8: 0,
            bit_depth_chroma_minus8: 0,
            num_temporal_layers: ((rbsp[2] >> 1) & 0x07) + 1,
            temporal_id_nested: rbsp[2] & 0x01 != 0,
            nal_length_size: 4,
            vps,
            sps,
            pps,
        })
    }

    /// Serializes the record with VPS, SPS and PPS arrays.
    pub fn to_bytes(&self) -> Result<Vec<u8>, MediaError> {
        if !matches!(self.nal_length_size, 1 | 2 | 4) {
            return Err(MediaError::InvalidVideo(format!(
                "NAL length size {} (expected 1, 2 or 4)",
                self.nal_length_size
            )));
        }
        let mut out = vec![1];
        out.extend_from_slice(&self.general_profile_tier_level);
        out.extend_from_slice(&[
            0xF0, // reserved + min_spatial_segmentation_idc (high bits) = 0
            0x00,
            0xFC, // reserved + parallelismType 0 (unknown)
            0xFC | (self.chroma_format_idc & 0x03),
            0xF8 | (self.bit_depth_luma_minus8 & 0x07),
            0xF8 | (self.bit_depth_chroma_minus8 & 0x07),
            0x00, // avgFrameRate 0 (unspecified)
            0x00,
            ((self.num_temporal_layers & 0x07) << 3)
                | (u8::from(self.temporal_id_nested) << 2)
                | (self.nal_length_size - 1),
            3,
        ]);
        for (kind, sets) in [
            (nal_type::VPS, &self.vps),
            (nal_type::SPS, &self.sps),
            (nal_type::PPS, &self.pps),
        ] {
            let count = u16::try_from(sets.len())
                .map_err(|_| MediaError::InvalidVideo("too many parameter sets".to_owned()))?;
            out.push(0x80 | kind); // array_completeness = 1
            out.extend_from_slice(&count.to_be_bytes());
            for set in sets {
                push_sized(&mut out, set)?;
            }
        }
        Ok(out)
    }
}

fn check_sets(vps: &[Vec<u8>], sps: &[Vec<u8>], pps: &[Vec<u8>]) -> Result<(), MediaError> {
    for (sets, kind, name) in [
        (vps, nal_type::VPS, "VPS"),
        (sps, nal_type::SPS, "SPS"),
        (pps, nal_type::PPS, "PPS"),
    ] {
        if sets.is_empty() {
            return Err(MediaError::InvalidVideo(format!(
                "HEVC config needs a {name}"
            )));
        }
        if let Some(bad) = sets
            .iter()
            .find(|s| s.len() < 2 || nal_unit_type(s) != Some(kind))
        {
            return Err(MediaError::InvalidVideo(format!(
                "{name} entry has NAL type {:?}",
                nal_unit_type(bad)
            )));
        }
    }
    Ok(())
}

/// Whether a length-prefixed access unit contains an IRAP picture (IDR, CRA, BLA).
pub fn is_keyframe(access_unit: &[u8], nal_length_size: u8) -> bool {
    nal::length_prefixed(access_unit, nal_length_size)
        .map_while(Result::ok)
        .any(|n| {
            nal_unit_type(n)
                .is_some_and(|t| (nal_type::BLA_W_LP..=nal_type::RSV_IRAP_23).contains(&t))
        })
}

/// Groups NAL units into access units (ITU-T H.265, 7.4.2.4.4): a new access unit starts at an
/// AUD, VPS, SPS, PPS, prefix SEI or reserved types 41-44 and 48-55, or at a slice segment with
/// `first_slice_segment_in_pic_flag` set, once the current one already has a slice.
pub fn group_access_units<'a>(nals: impl IntoIterator<Item = &'a [u8]>) -> Vec<Vec<&'a [u8]>> {
    group_by(nals, |nal| {
        let kind = nal_unit_type(nal).unwrap_or(63);
        let starts = match kind {
            nal_type::VPS..=nal_type::AUD | nal_type::PREFIX_SEI | 41..=44 | 48..=55 => true,
            // first_slice_segment_in_pic_flag is the first bit after the 2-byte header.
            k if is_vcl(k) => nal.get(2).is_some_and(|b| b & 0x80 != 0),
            _ => false,
        };
        (starts, is_vcl(kind))
    })
}

/// Converts an HEVC Annex-B elementary stream into an `hvcC` record and access units with
/// 4-byte NAL lengths.
pub fn annexb_to_hvcc(data: &[u8]) -> Result<LengthPrefixedStream, MediaError> {
    let nals: Vec<&[u8]> = nal::annexb(data).collect();
    let first_of = |kind| {
        nals.iter()
            .copied()
            .filter(move |n| nal_unit_type(n) == Some(kind))
            .take(1)
            .collect::<Vec<_>>()
    };
    let config = HevcDecoderConfig::from_parameter_sets(
        &first_of(nal_type::VPS),
        &first_of(nal_type::SPS),
        &first_of(nal_type::PPS),
    )?;
    let access_units: Vec<Vec<u8>> = group_access_units(nals.iter().copied())
        .into_iter()
        .filter(|au| au.iter().any(|n| nal_unit_type(n).is_some_and(is_vcl)))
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

    // Main profile, level 3.0 parameter sets in the shape x265 writes them (the SPS has an
    // emulation prevention byte inside the constraint flags).
    const VPS: &[u8] = &[0x40, 0x01, 0x0C, 0x01, 0xFF, 0xFF, 0x01, 0x60];
    const SPS: &[u8] = &[
        0x42, 0x01, 0x01, 0x01, 0x60, 0x00, 0x00, 0x03, 0x00, 0x90, 0x00, 0x00, 0x03, 0x00, 0x00,
        0x03, 0x00, 0x5A, 0xA0, 0x05,
    ];
    const PPS: &[u8] = &[0x44, 0x01, 0xC1, 0x72, 0xB4, 0x62, 0x40];

    #[test]
    fn nal_types() {
        assert_eq!(nal_unit_type(VPS), Some(nal_type::VPS));
        assert_eq!(nal_unit_type(SPS), Some(nal_type::SPS));
        assert_eq!(nal_unit_type(PPS), Some(nal_type::PPS));
        assert_eq!(nal_unit_type(&[0x26, 0x01]), Some(nal_type::IDR_W_RADL));
        assert_eq!(nal_unit_type(&[0x28, 0x01]), Some(nal_type::IDR_N_LP));
        assert_eq!(nal_unit_type(&[0x2A, 0x01]), Some(nal_type::CRA));
    }

    #[test]
    fn build_and_parse_record() {
        let cfg = HevcDecoderConfig::from_parameter_sets(&[VPS], &[SPS], &[PPS]).unwrap();
        // RBSP after unescaping: 01 60 00 00 00 90 00 00 00 00 00 5A.
        assert_eq!(
            cfg.general_profile_tier_level,
            [0x01, 0x60, 0, 0, 0, 0x90, 0, 0, 0, 0, 0, 0x5A]
        );
        assert_eq!(cfg.profile_idc(), 1);
        assert_eq!(cfg.level_idc(), 90);
        assert_eq!(cfg.num_temporal_layers, 1);
        assert!(cfg.temporal_id_nested);
        let bytes = cfg.to_bytes().unwrap();
        assert_eq!(
            bytes.len(),
            23 + 3 * 3 + 2 * 3 + VPS.len() + SPS.len() + PPS.len()
        );
        assert_eq!(bytes[21], 0x0F); // 1 temporal layer, nested, 4-byte lengths
        let parsed = HevcDecoderConfig::parse(&bytes).unwrap();
        assert_eq!(parsed, cfg);
    }

    #[test]
    fn parse_rejects_malformed_records() {
        let good = HevcDecoderConfig::from_parameter_sets(&[VPS], &[SPS], &[PPS])
            .unwrap()
            .to_bytes()
            .unwrap();
        for len in 0..good.len() {
            assert!(HevcDecoderConfig::parse(&good[..len]).is_err(), "len {len}");
        }
        let mut bad_version = good.clone();
        bad_version[0] = 0;
        assert!(HevcDecoderConfig::parse(&bad_version).is_err());
        assert!(HevcDecoderConfig::from_parameter_sets(&[], &[SPS], &[PPS]).is_err());
        assert!(HevcDecoderConfig::from_parameter_sets(&[VPS], &[PPS], &[SPS]).is_err());
        assert!(HevcDecoderConfig::from_parameter_sets(&[VPS], &[&SPS[..6]], &[PPS]).is_err());
    }

    #[test]
    fn access_units_and_keyframes() {
        let aud: &[u8] = &[0x46, 0x01, 0x50];
        let idr0: &[u8] = &[0x26, 0x01, 0xAF]; // first_slice_segment_in_pic_flag = 1
        let idr1: &[u8] = &[0x26, 0x01, 0x20]; // dependent slice segment of the same picture
        let trail: &[u8] = &[0x02, 0x01, 0xD0];
        let units = group_access_units([VPS, SPS, PPS, idr0, idr1, trail, aud, trail]);
        assert_eq!(
            units,
            vec![
                vec![VPS, SPS, PPS, idr0, idr1],
                vec![trail],
                vec![aud, trail]
            ]
        );
        let au = nal::to_length_prefixed([idr0, idr1]);
        assert!(is_keyframe(&au, 4));
        assert!(!is_keyframe(&nal::to_length_prefixed([trail]), 4));
    }

    #[test]
    fn annexb_conversion() {
        let mut data = Vec::new();
        for nal in [
            VPS,
            SPS,
            PPS,
            &[0x26, 0x01, 0xAF][..],
            &[0x02, 0x01, 0xD0][..],
        ] {
            data.extend_from_slice(&[0, 0, 0, 1]);
            data.extend_from_slice(nal);
        }
        let stream = annexb_to_hvcc(&data).unwrap();
        let cfg = HevcDecoderConfig::parse(&stream.config).unwrap();
        assert_eq!(cfg.vps, vec![VPS.to_vec()]);
        assert_eq!(stream.access_units.len(), 2);
        assert!(is_keyframe(&stream.access_units[0], 4));
        assert!(annexb_to_hvcc(&[0, 0, 1, 0x26, 0x01, 0xAF]).is_err());
    }
}
