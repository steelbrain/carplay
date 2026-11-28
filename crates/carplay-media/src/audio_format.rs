//! Audio stream formats and the decoder headers they need.
//!
//! CarPlay describes an audio stream by codec, sample rate, channel count and samples per
//! packet; it sends neither an AudioSpecificConfig nor an Opus header. [`audio_specific_config`]
//! (ISO/IEC 14496-3, 1.6.2.1) and [`opus_head`] (RFC 7845, 5.1) build them from those values.

use std::time::Duration;

use crate::MediaError;

/// Audio codec of a stream. Compressed codecs take one packet per `AudioOutput::push`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum AudioCodec {
    /// Uncompressed signed 16-bit little-endian PCM, channels interleaved.
    PcmS16Le,
    /// Uncompressed signed 16-bit big-endian PCM, channels interleaved (the RTP "L16" byte
    /// order CarPlay uses on the wire).
    PcmS16Be,
    /// Uncompressed signed 24-bit big-endian PCM packed in 3 bytes per sample, channels
    /// interleaved (RTP "L24", RFC 3190).
    PcmS24Be,
    /// AAC Low Complexity (audio object type 2): one raw access unit per packet, no ADTS.
    AacLc,
    /// AAC Enhanced Low Delay (audio object type 39): one raw access unit per packet.
    AacEld,
    /// Opus: one raw packet per push (as carried in RTP), no Ogg framing.
    Opus,
    /// Apple Lossless with 16-bit samples: one packet per push.
    Alac16,
    /// Apple Lossless with 24-bit samples: one packet per push.
    Alac24,
}

impl AudioCodec {
    /// MPEG-4 audio object type for the AAC codecs, `None` otherwise.
    pub fn object_type(self) -> Option<u8> {
        match self {
            Self::AacLc => Some(OBJECT_TYPE_AAC_LC),
            Self::AacEld => Some(OBJECT_TYPE_ER_AAC_ELD),
            Self::PcmS16Le
            | Self::PcmS16Be
            | Self::PcmS24Be
            | Self::Opus
            | Self::Alac16
            | Self::Alac24 => None,
        }
    }

    /// Whether the codec is uncompressed PCM.
    pub fn is_pcm(self) -> bool {
        self.pcm_bytes_per_sample().is_some()
    }

    /// Bytes per sample of the PCM codecs, `None` for compressed ones.
    pub fn pcm_bytes_per_sample(self) -> Option<usize> {
        match self {
            Self::PcmS16Le | Self::PcmS16Be => Some(2),
            Self::PcmS24Be => Some(3),
            Self::AacLc | Self::AacEld | Self::Opus | Self::Alac16 | Self::Alac24 => None,
        }
    }

    /// Bits per sample of the ALAC codecs, `None` for the others.
    pub fn alac_bit_depth(self) -> Option<u8> {
        match self {
            Self::Alac16 => Some(16),
            Self::Alac24 => Some(24),
            _ => None,
        }
    }
}

/// MPEG-4 audio object type for AAC LC.
pub const OBJECT_TYPE_AAC_LC: u8 = 2;
/// MPEG-4 audio object type for ER AAC ELD.
pub const OBJECT_TYPE_ER_AAC_ELD: u8 = 39;
/// Rate the Opus decoder always outputs, whatever the encoder's input rate was.
pub const OPUS_OUTPUT_RATE: u32 = 48_000;
/// Largest channel count accepted (7.1).
pub const MAX_CHANNELS: u8 = 8;

/// Description of one audio stream.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct AudioFormat {
    /// Codec of the packets passed to `AudioOutput::push`.
    pub codec: AudioCodec,
    /// Sample rate in Hz, e.g. 48000, 44100, 24000, 16000. For Opus this is the encoder's
    /// input rate (8, 12, 16, 24 or 48 kHz); decoded Opus is always 48 kHz.
    pub sample_rate: u32,
    /// Channel count: 1 to 8 (1 or 2 for Opus).
    pub channels: u8,
    /// Samples per channel in one packet: 1024 or 960 for AAC LC, 512 or 480 for AAC ELD,
    /// the `alac` atom's frame length for ALAC. For PCM and Opus it is only range-checked
    /// (at most 120 ms for Opus); decoding does not depend on it.
    pub frames_per_packet: u32,
}

impl AudioFormat {
    /// Checks the format and returns the decoder's extradata: an AudioSpecificConfig for AAC,
    /// an `OpusHead` for Opus, the `alac` atom for ALAC, `None` for PCM.
    pub fn decoder_config(&self) -> Result<Option<Vec<u8>>, MediaError> {
        self.validate()?;
        match self.codec {
            AudioCodec::PcmS16Le | AudioCodec::PcmS16Be | AudioCodec::PcmS24Be => Ok(None),
            AudioCodec::Opus => opus_head(self.channels, self.sample_rate).map(Some),
            AudioCodec::Alac16 | AudioCodec::Alac24 => Ok(Some(alac_atom(
                self.frames_per_packet,
                self.codec.alac_bit_depth().unwrap_or(16),
                self.channels,
                self.sample_rate,
            ))),
            AudioCodec::AacLc => audio_specific_config(
                OBJECT_TYPE_AAC_LC,
                self.sample_rate,
                self.channels,
                self.frames_per_packet,
            )
            .map(Some),
            AudioCodec::AacEld => audio_specific_config(
                OBJECT_TYPE_ER_AAC_ELD,
                self.sample_rate,
                self.channels,
                self.frames_per_packet,
            )
            .map(Some),
        }
    }

    /// Sample rate of the decoded output.
    pub fn output_sample_rate(&self) -> u32 {
        match self.codec {
            AudioCodec::Opus => OPUS_OUTPUT_RATE,
            _ => self.sample_rate,
        }
    }

    /// Checks that the rate, channel count and packet size are usable for the codec.
    pub fn validate(&self) -> Result<(), MediaError> {
        if !(8_000..=192_000).contains(&self.sample_rate) {
            return Err(MediaError::InvalidAudioFormat(format!(
                "sample rate {} Hz outside 8000..=192000",
                self.sample_rate
            )));
        }
        if self.channels == 0 || self.channels > MAX_CHANNELS {
            return Err(MediaError::InvalidAudioFormat(format!(
                "{} channels (expected 1..={MAX_CHANNELS})",
                self.channels
            )));
        }
        if self.codec == AudioCodec::Opus {
            if !matches!(self.sample_rate, 8_000 | 12_000 | 16_000 | 24_000 | 48_000) {
                return Err(MediaError::InvalidAudioFormat(format!(
                    "Opus input rate {} Hz (expected 8, 12, 16, 24 or 48 kHz)",
                    self.sample_rate
                )));
            }
            if self.channels > 2 {
                return Err(MediaError::InvalidAudioFormat(format!(
                    "{} Opus channels (expected 1 or 2)",
                    self.channels
                )));
            }
        }
        let packet_ok = match self.codec {
            AudioCodec::PcmS16Le | AudioCodec::PcmS16Be | AudioCodec::PcmS24Be => {
                (1..=65_536).contains(&self.frames_per_packet)
            }
            // Opus packets carry at most 120 ms.
            AudioCodec::Opus => {
                (1..=self.sample_rate / 1000 * 120).contains(&self.frames_per_packet)
            }
            AudioCodec::AacLc => matches!(self.frames_per_packet, 1024 | 960),
            AudioCodec::AacEld => matches!(self.frames_per_packet, 512 | 480),
            // AirPlay sends 352; encoders go up to 4096 and more.
            AudioCodec::Alac16 | AudioCodec::Alac24 => {
                (1..=ALAC_MAX_FRAME_LENGTH).contains(&self.frames_per_packet)
            }
        };
        if !packet_ok {
            return Err(MediaError::InvalidAudioFormat(format!(
                "{} samples per packet is not valid for {:?}",
                self.frames_per_packet, self.codec
            )));
        }
        Ok(())
    }

    /// Bytes per sample frame (all channels) of this PCM format; compressed formats count
    /// as 16-bit.
    pub fn bytes_per_frame(&self) -> usize {
        usize::from(self.channels) * self.codec.pcm_bytes_per_sample().unwrap_or(2)
    }
}

/// Largest ALAC frame length accepted.
pub const ALAC_MAX_FRAME_LENGTH: u32 = 16_384;

/// Builds the 36-byte `alac` atom (size, `alac`, version 0, then the 24-byte
/// ALACSpecificConfig) that libavcodec and MP4 files carry as the ALAC "magic cookie".
///
/// The Rice parameters (pb 40, mb 10, kb 14) and maximum run (255) are the values Apple's
/// encoder uses and AirPlay announces (`a=fmtp:96 352 0 16 40 10 14 2 255 0 0 44100`);
/// maximum frame bytes and average bit rate are 0 (unknown), which decoders accept.
///
/// ```
/// let atom = carplay_media::alac_atom(352, 16, 2, 44_100);
/// assert_eq!(&atom[4..8], b"alac");
/// assert_eq!(atom[12..], [
///     0, 0, 1, 96, 0, 16, 40, 10, 14, 2, 0, 255, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0xAC, 0x44,
/// ]);
/// ```
pub fn alac_atom(frame_length: u32, bit_depth: u8, channels: u8, sample_rate: u32) -> Vec<u8> {
    const SIZE: u32 = 36;
    let mut atom = Vec::with_capacity(36);
    atom.extend_from_slice(&SIZE.to_be_bytes());
    atom.extend_from_slice(b"alac");
    atom.extend_from_slice(&[0; 4]); // version and flags
    atom.extend_from_slice(&frame_length.to_be_bytes());
    atom.push(0); // compatible version
    atom.push(bit_depth);
    atom.extend_from_slice(&[40, 10, 14]); // pb, mb, kb
    atom.push(channels);
    atom.extend_from_slice(&255u16.to_be_bytes()); // maximum run
    atom.extend_from_slice(&0u32.to_be_bytes()); // maximum frame bytes
    atom.extend_from_slice(&0u32.to_be_bytes()); // average bit rate
    atom.extend_from_slice(&sample_rate.to_be_bytes());
    atom
}

/// Builds an AudioSpecificConfig for AAC LC (object type 2) or AAC ELD (object type 39).
///
/// `frame_length` selects the frame length flag: 1024/960 for LC, 512/480 for ELD. Rates
/// without a standard sampling frequency index are written with the 24-bit escape.
///
/// ```
/// // AAC-ELD, 44.1 kHz stereo, 480 samples per frame.
/// let asc = carplay_media::audio_specific_config(39, 44_100, 2, 480).unwrap();
/// assert_eq!(asc, [0xF8, 0xE8, 0x50, 0x00]);
/// ```
pub fn audio_specific_config(
    object_type: u8,
    sample_rate: u32,
    channels: u8,
    frame_length: u32,
) -> Result<Vec<u8>, MediaError> {
    let channel_config = channel_configuration(channels)?;
    if sample_rate == 0 || sample_rate >= 1 << 24 {
        return Err(MediaError::InvalidAudioFormat(format!(
            "sample rate {sample_rate} Hz cannot be signalled"
        )));
    }

    let mut w = BitWriter::default();
    // audioObjectType, with the escape for types >= 31.
    if object_type >= 31 {
        w.put(31, 5);
        w.put(u32::from(object_type - 32), 6);
    } else {
        w.put(u32::from(object_type), 5);
    }
    // samplingFrequencyIndex (or 0xF + 24-bit samplingFrequency).
    if let Some(index) = sampling_frequency_index(sample_rate) {
        w.put(u32::from(index), 4);
    } else {
        w.put(0xF, 4);
        w.put(sample_rate, 24);
    }
    w.put(u32::from(channel_config), 4);

    match object_type {
        OBJECT_TYPE_AAC_LC => {
            // GASpecificConfig: frameLengthFlag, dependsOnCoreCoder, extensionFlag.
            let short_frames = match frame_length {
                1024 => 0,
                960 => 1,
                other => {
                    return Err(MediaError::InvalidAudioFormat(format!(
                        "AAC LC frame length {other} (expected 1024 or 960)"
                    )));
                }
            };
            w.put(short_frames, 1);
            w.put(0, 1);
            w.put(0, 1);
        }
        OBJECT_TYPE_ER_AAC_ELD => {
            // ELDSpecificConfig.
            let short_frames = match frame_length {
                512 => 0,
                480 => 1,
                other => {
                    return Err(MediaError::InvalidAudioFormat(format!(
                        "AAC ELD frame length {other} (expected 512 or 480)"
                    )));
                }
            };
            w.put(short_frames, 1); // frameLengthFlag
            w.put(0, 1); // aacSectionDataResilienceFlag
            w.put(0, 1); // aacScalefactorDataResilienceFlag
            w.put(0, 1); // aacSpectralDataResilienceFlag
            w.put(0, 1); // ldSbrPresentFlag
            w.put(0, 4); // eldExtType = ELDEXT_TERM
            // Error-resilient object types carry epConfig after the specific config.
            w.put(0, 2);
        }
        other => {
            return Err(MediaError::InvalidAudioFormat(format!(
                "audio object type {other} is not supported (only 2 = AAC LC and 39 = AAC ELD)"
            )));
        }
    }
    Ok(w.finish())
}

/// Builds the 19-byte `OpusHead` identification header (RFC 7845, 5.1) that tells the Opus
/// decoder the channel count: version 1, no pre-skip, unity output gain, channel mapping
/// family 0 (mono or stereo).
pub fn opus_head(channels: u8, input_sample_rate: u32) -> Result<Vec<u8>, MediaError> {
    if !(1..=2).contains(&channels) {
        return Err(MediaError::InvalidAudioFormat(format!(
            "{channels} Opus channels (expected 1 or 2)"
        )));
    }
    let mut head = Vec::with_capacity(19);
    head.extend_from_slice(b"OpusHead");
    head.push(1); // version
    head.push(channels);
    head.extend_from_slice(&0u16.to_le_bytes()); // pre-skip
    head.extend_from_slice(&input_sample_rate.to_le_bytes());
    head.extend_from_slice(&0i16.to_le_bytes()); // output gain
    head.push(0); // channel mapping family
    Ok(head)
}

/// Smallest jitter cushion of an `AudioOutput` until `set_playout` is called.
pub const DEFAULT_CUSHION: Duration = Duration::from_millis(60);
/// Largest jitter cushion of an `AudioOutput` until `set_playout` is called.
pub const DEFAULT_MAX_CUSHION: Duration = Duration::from_millis(250);

/// Converts a level change in decibels to a linear gain (`-6.0` is about `0.5`).
pub fn db_to_gain(db: f32) -> f32 {
    if db.is_nan() {
        return 1.0;
    }
    10f32.powf(db / 20.0)
}

/// Index into the MPEG-4 sampling frequency table (ISO/IEC 14496-3, table 1.18).
pub fn sampling_frequency_index(sample_rate: u32) -> Option<u8> {
    const RATES: [u32; 13] = [
        96_000, 88_200, 64_000, 48_000, 44_100, 32_000, 24_000, 22_050, 16_000, 12_000, 11_025,
        8_000, 7_350,
    ];
    RATES
        .iter()
        .position(|&rate| rate == sample_rate)
        .and_then(|index| u8::try_from(index).ok())
}

/// MPEG-4 channelConfiguration for a channel count (1-6 map directly, 8 is 7.1).
fn channel_configuration(channels: u8) -> Result<u8, MediaError> {
    match channels {
        1..=6 => Ok(channels),
        8 => Ok(7),
        other => Err(MediaError::InvalidAudioFormat(format!(
            "{other} channels has no MPEG-4 channel configuration"
        ))),
    }
}

/// MSB-first bit writer.
#[derive(Debug, Default)]
struct BitWriter {
    bytes: Vec<u8>,
    bits_in_last: u8,
}

impl BitWriter {
    /// Appends the low `count` bits of `value`, most significant first.
    fn put(&mut self, value: u32, count: u8) {
        for shift in (0..count).rev() {
            let bit = u8::from((value >> shift) & 1 == 1);
            if self.bits_in_last == 0 {
                self.bytes.push(0);
            }
            if let Some(last) = self.bytes.last_mut() {
                *last |= bit << (7 - self.bits_in_last);
            }
            self.bits_in_last = (self.bits_in_last + 1) % 8;
        }
    }

    /// Returns the bytes, zero-padded to a byte boundary.
    fn finish(self) -> Vec<u8> {
        self.bytes
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn aac_lc_configs() {
        // Well-known values: 44.1 kHz stereo is 0x1210, 48 kHz stereo is 0x1190.
        assert_eq!(
            audio_specific_config(2, 44_100, 2, 1024).unwrap(),
            [0x12, 0x10]
        );
        assert_eq!(
            audio_specific_config(2, 48_000, 2, 1024).unwrap(),
            [0x11, 0x90]
        );
        // 16 kHz mono: 00010 1000 0001 000 -> 0x14 0x08.
        assert_eq!(
            audio_specific_config(2, 16_000, 1, 1024).unwrap(),
            [0x14, 0x08]
        );
        // 960-sample frames set frameLengthFlag: 00010 0011 0010 100 -> 0x11 0x94.
        assert_eq!(
            audio_specific_config(2, 48_000, 2, 960).unwrap(),
            [0x11, 0x94]
        );
    }

    #[test]
    fn aac_eld_configs() {
        // 44.1 kHz stereo, 480 samples: the AAC-ELD config AirPlay uses.
        assert_eq!(
            audio_specific_config(39, 44_100, 2, 480).unwrap(),
            [0xF8, 0xE8, 0x50, 0x00]
        );
        // 11111 000111 0011 0010 1 0000 0000 00 -> 48 kHz stereo, 480 samples.
        assert_eq!(
            audio_specific_config(39, 48_000, 2, 480).unwrap(),
            [0xF8, 0xE6, 0x50, 0x00]
        );
        // 512-sample frames clear frameLengthFlag.
        assert_eq!(
            audio_specific_config(39, 48_000, 2, 512).unwrap(),
            [0xF8, 0xE6, 0x40, 0x00]
        );
        // 16 kHz mono (telephony): 11111 000111 1000 0001 1 0000 0000 00.
        assert_eq!(
            audio_specific_config(39, 16_000, 1, 480).unwrap(),
            [0xF8, 0xF0, 0x30, 0x00]
        );
    }

    #[test]
    fn escaped_sampling_frequency() {
        // 37800 Hz has no index: 00010 1111 <24-bit rate> 0010 000.
        let asc = audio_specific_config(2, 37_800, 2, 1024).unwrap();
        let mut expected = BitWriter::default();
        expected.put(2, 5);
        expected.put(0xF, 4);
        expected.put(37_800, 24);
        expected.put(2, 4);
        expected.put(0, 3);
        assert_eq!(asc, expected.finish());
        assert_eq!(asc.len(), 5);
    }

    #[test]
    fn rejects_bad_parameters() {
        assert!(audio_specific_config(2, 48_000, 2, 512).is_err());
        assert!(audio_specific_config(39, 48_000, 2, 1024).is_err());
        assert!(audio_specific_config(5, 48_000, 2, 1024).is_err());
        assert!(audio_specific_config(2, 48_000, 0, 1024).is_err());
        assert!(audio_specific_config(2, 48_000, 7, 1024).is_err());
        assert!(audio_specific_config(2, 0, 2, 1024).is_err());
    }

    #[test]
    fn opus_header() {
        let head = opus_head(1, 16_000).unwrap();
        assert_eq!(
            head,
            [
                b'O', b'p', b'u', b's', b'H', b'e', b'a', b'd', 1, 1, 0, 0, 0x80, 0x3E, 0, 0, 0, 0,
                0
            ]
        );
        assert!(opus_head(0, 48_000).is_err());
        assert!(opus_head(3, 48_000).is_err());
    }

    #[test]
    fn decibels() {
        assert!((db_to_gain(0.0) - 1.0).abs() < 1e-6);
        assert!((db_to_gain(-6.0) - 0.501_187).abs() < 1e-4);
        assert!((db_to_gain(-20.0) - 0.1).abs() < 1e-6);
        assert!(db_to_gain(f32::NEG_INFINITY).abs() < f32::EPSILON);
        assert!((db_to_gain(f32::NAN) - 1.0).abs() < f32::EPSILON);
    }

    #[test]
    fn format_validation() {
        let lc = AudioFormat {
            codec: AudioCodec::AacLc,
            sample_rate: 48_000,
            channels: 2,
            frames_per_packet: 1024,
        };
        assert_eq!(lc.decoder_config().unwrap(), Some(vec![0x11, 0x90]));
        let pcm = AudioFormat {
            codec: AudioCodec::PcmS16Be,
            frames_per_packet: 352,
            ..lc
        };
        assert_eq!(pcm.decoder_config().unwrap(), None);
        assert_eq!(pcm.bytes_per_frame(), 4);
        assert!(pcm.codec.is_pcm());
        let opus = AudioFormat {
            codec: AudioCodec::Opus,
            sample_rate: 24_000,
            channels: 1,
            frames_per_packet: 480,
        };
        assert_eq!(opus.decoder_config().unwrap().map(|h| h.len()), Some(19));
        assert_eq!(opus.output_sample_rate(), 48_000);
        assert_eq!(lc.output_sample_rate(), 48_000);
        let opus_44 = AudioFormat {
            sample_rate: 44_100,
            ..opus
        };
        assert!(opus_44.validate().is_err());
        let opus_surround = AudioFormat {
            channels: 6,
            ..opus
        };
        assert!(opus_surround.validate().is_err());
        let bad_rate = AudioFormat {
            sample_rate: 4_000,
            ..lc
        };
        assert!(bad_rate.validate().is_err());
        let bad_eld = AudioFormat {
            codec: AudioCodec::AacEld,
            ..lc
        };
        assert!(bad_eld.validate().is_err());
    }

    #[test]
    fn bit_writer_pads() {
        let mut w = BitWriter::default();
        w.put(0b101, 3);
        assert_eq!(w.finish(), [0b1010_0000]);
    }
}
