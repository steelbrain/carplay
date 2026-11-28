//! Decoding of the `audioFormat` bit a stream SETUP selects.

/// Audio codec of a stream.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum AudioCodec {
    /// Linear PCM, big-endian signed samples.
    Pcm,
    /// Apple Lossless.
    Alac,
    /// AAC Low Complexity, one raw access unit per packet.
    AacLc,
    /// AAC Enhanced Low Delay, one raw access unit per packet.
    AacEld,
    /// Opus, one raw packet per RTP payload.
    Opus,
}

/// A concrete stream format.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct AudioFormat {
    /// Codec.
    pub codec: AudioCodec,
    /// Sample rate in Hz.
    pub sample_rate: u32,
    /// Channel count.
    pub channels: u8,
    /// Bits per sample (PCM/ALAC); 16 for compressed formats.
    pub bits_per_sample: u8,
}

const fn format(codec: AudioCodec, sample_rate: u32, channels: u8, bits: u8) -> AudioFormat {
    AudioFormat {
        codec,
        sample_rate,
        channels,
        bits_per_sample: bits,
    }
}

/// Maps a single `audioFormat` bit (the value carried in SETUP, e.g. `0x800000`) to a format.
pub fn decode(bit: u64) -> Option<AudioFormat> {
    use AudioCodec::{AacEld, AacLc, Alac, Opus, Pcm};
    if bit.count_ones() != 1 {
        return None;
    }
    Some(match bit.trailing_zeros() {
        2 => format(Pcm, 8_000, 1, 16),
        3 => format(Pcm, 8_000, 2, 16),
        4 => format(Pcm, 16_000, 1, 16),
        5 => format(Pcm, 16_000, 2, 16),
        6 => format(Pcm, 24_000, 1, 16),
        7 => format(Pcm, 24_000, 2, 16),
        8 => format(Pcm, 32_000, 1, 16),
        9 => format(Pcm, 32_000, 2, 16),
        10 => format(Pcm, 44_100, 1, 16),
        11 => format(Pcm, 44_100, 2, 16),
        12 => format(Pcm, 44_100, 1, 24),
        13 => format(Pcm, 44_100, 2, 24),
        14 => format(Pcm, 48_000, 1, 16),
        15 => format(Pcm, 48_000, 2, 16),
        16 => format(Pcm, 48_000, 1, 24),
        17 => format(Pcm, 48_000, 2, 24),
        18 => format(Alac, 44_100, 2, 16),
        19 => format(Alac, 44_100, 2, 24),
        20 => format(Alac, 48_000, 2, 16),
        21 => format(Alac, 48_000, 2, 24),
        22 => format(AacLc, 44_100, 2, 16),
        23 => format(AacLc, 48_000, 2, 16),
        24 => format(AacEld, 44_100, 2, 16),
        25 => format(AacEld, 48_000, 2, 16),
        26 => format(AacEld, 16_000, 1, 16),
        27 => format(AacEld, 24_000, 1, 16),
        28 => format(Opus, 16_000, 1, 16),
        29 => format(Opus, 24_000, 1, 16),
        30 => format(Opus, 48_000, 1, 16),
        31 => format(AacEld, 44_100, 1, 16),
        32 => format(AacEld, 48_000, 1, 16),
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decodes_known_bits() {
        assert_eq!(
            decode(0x80_0000),
            Some(format(AudioCodec::AacLc, 48_000, 2, 16))
        );
        assert_eq!(decode(0x10), Some(format(AudioCodec::Pcm, 16_000, 1, 16)));
        assert_eq!(
            decode(0x4000_0000),
            Some(format(AudioCodec::Opus, 48_000, 1, 16))
        );
        assert_eq!(decode(0), None);
        assert_eq!(decode(0x30), None, "more than one bit");
        assert_eq!(decode(1 << 40), None);
    }

    #[test]
    fn every_advertised_bit_decodes() {
        for entry in crate::info::default_audio_formats() {
            for mask in [entry.input_formats, entry.output_formats] {
                for bit in 0..64 {
                    if mask & (1 << bit) != 0 {
                        assert!(decode(1 << bit).is_some(), "bit {bit} undecodable");
                    }
                }
            }
        }
    }
}
