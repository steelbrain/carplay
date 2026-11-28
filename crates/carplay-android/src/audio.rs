//! Audio streams in the form Android takes them: a `MediaFormat` description for `MediaCodec`
//! (AAC, Opus) or `AudioTrack` (PCM), and PCM in Android's byte order.
//!
//! CarPlay sends 16-bit PCM big-endian and sends no decoder headers; `AudioTrack` plays
//! little-endian, and `MediaCodec` needs an AudioSpecificConfig (AAC) or an `OpusHead` plus
//! the codec delay and seek pre-roll (Opus) as codec-specific data.

use carplay_airplay::audio_format::{AudioCodec as WireCodec, AudioFormat as WireFormat};
use carplay_airplay::info::stream_type;
use carplay_airplay::session::AudioStreamInfo;
use carplay_media::{AudioCodec, AudioFormat};
use serde::Serialize;

/// The MIME type of streams played as PCM straight into `AudioTrack`.
pub const PCM_MIME: &str = "audio/raw";

/// Seek pre-roll for Opus, in nanoseconds (RFC 7845 recommends 80 ms).
const OPUS_SEEK_PREROLL_NS: u64 = 80_000_000;

/// How to play one audio stream.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AudioOpen {
    /// Stream ID.
    pub stream: u64,
    /// `audio/raw` (16-bit little-endian PCM for `AudioTrack`), `audio/mp4a-latm` or
    /// `audio/opus`.
    pub mime: &'static str,
    /// Sample rate of the decoded audio (and of the `MediaFormat`).
    pub sample_rate: u32,
    /// Channel count.
    pub channels: u8,
    /// `csd-0`, `csd-1`, `csd-2`, as the codec needs them.
    #[serde(skip)]
    pub csd: Vec<Vec<u8>>,
    /// CarPlay audio type: `media`, `telephony`, `speechRecognition`, `alert`, `default`, ...
    pub audio_type: String,
    /// CarPlay stream type: 100 main, 101 alternate, 102 main high.
    pub stream_type: i64,
    /// Whether ducking applies (everything but alternate audio).
    pub duckable: bool,
    /// The RTP clock: the stream's own sample rate (Opus included, though it decodes at
    /// 48 kHz).
    pub clock_rate: u32,
    /// The range the playout cushion moves in (see [`crate::playout::range`]).
    pub cushion_min_ms: u32,
    /// Its top; the app sizes the `AudioTrack` buffer for it.
    pub cushion_max_ms: u32,
}

/// Describes how to play `stream`, or `None` if Android cannot play its format.
pub fn playback(stream: &AudioStreamInfo) -> Option<AudioOpen> {
    let WireFormat {
        codec,
        sample_rate,
        channels,
        bits_per_sample,
    } = stream.format;
    let (codec, mime, default_frames) = match codec {
        WireCodec::Pcm if bits_per_sample == 16 => {
            (AudioCodec::PcmS16Be, PCM_MIME, sample_rate / 100)
        }
        WireCodec::AacLc => (AudioCodec::AacLc, "audio/mp4a-latm", 1024),
        WireCodec::AacEld => (AudioCodec::AacEld, "audio/mp4a-latm", 480),
        WireCodec::Opus => (AudioCodec::Opus, "audio/opus", sample_rate / 50),
        _ => return None,
    };
    let format = AudioFormat {
        codec,
        sample_rate,
        channels,
        frames_per_packet: stream.frames_per_packet.unwrap_or(default_frames),
    };
    let mut csd = Vec::new();
    if let Some(header) = format.decoder_config().ok()? {
        csd.push(header);
    }
    if codec == AudioCodec::Opus {
        // Codec delay (the OpusHead pre-skip, 0) and seek pre-roll, u64 little-endian ns.
        csd.push(0u64.to_le_bytes().to_vec());
        csd.push(OPUS_SEEK_PREROLL_NS.to_le_bytes().to_vec());
    }
    let cushion = crate::playout::range(stream);
    Some(AudioOpen {
        stream: stream.id.0,
        mime,
        sample_rate: format.output_sample_rate(),
        channels,
        csd,
        audio_type: stream.audio_type.clone(),
        stream_type: stream.stream_type,
        duckable: stream.stream_type != stream_type::ALT_AUDIO,
        clock_rate: sample_rate,
        cushion_min_ms: millis(cushion.min),
        cushion_max_ms: millis(cushion.max),
    })
}

fn millis(duration: std::time::Duration) -> u32 {
    u32::try_from(duration.as_millis()).unwrap_or(u32::MAX)
}

/// Swaps the bytes of 16-bit samples (big-endian to little-endian and back). A trailing odd
/// byte is dropped.
pub fn swap16(data: &[u8]) -> Vec<u8> {
    data.as_chunks::<2>()
        .0
        .iter()
        .flat_map(|&[high, low]| [low, high])
        .collect()
}

/// Microphone packets per second: every packet carries 20 ms.
const MIC_PACKETS_PER_SECOND: u32 = 50;

/// Opus microphone bit rates, the same as the Linux receiver's: 32 kbit/s up to 16 kHz,
/// 48 kbit/s at 24 kHz (Siri), 64 kbit/s at 48 kHz (calls).
const OPUS_MIC_BITRATE_NARROW: u32 = 32_000;
const OPUS_MIC_BITRATE_SPEECH: u32 = 48_000;
const OPUS_MIC_BITRATE_FULLBAND: u32 = 64_000;

/// Largest PCM microphone payload: larger packets leave as IP fragments, and fragmented
/// microphone packets went unheard. The Linux receiver uses the same.
const MAX_PCM_MIC_PAYLOAD: u32 = 1200;

/// How the microphone goes to the phone.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum MicCodec {
    /// 16-bit PCM (big-endian on the wire; the app captures little-endian).
    Pcm,
    /// One Opus packet of 20 ms per RTP packet, encoded by the app.
    Opus,
}

/// The microphone format of a stream. The phone uses one format for both directions of a
/// stream, so this is the stream's own format.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MicFormat {
    /// PCM or Opus.
    pub codec: MicCodec,
    /// Capture and RTP clock rate.
    pub sample_rate: u32,
    /// Channel count (Opus streams are mono).
    pub channels: u8,
    /// Frames per packet: 20 ms, the RTP timestamp step for Opus (320, 480 or 960); for PCM
    /// 20 ms or less, so a packet stays within [`MAX_PCM_MIC_PAYLOAD`] bytes.
    pub frames_per_packet: u32,
    /// Opus encoder bit rate in bit/s; 0 for PCM.
    pub bitrate: u32,
}

/// The microphone format for a stream that wants it: 16-bit PCM or Opus at the stream's rate
/// and channel count, or `None` for anything else.
pub fn microphone_format(stream: &AudioStreamInfo) -> Option<MicFormat> {
    if !stream.wants_microphone {
        return None;
    }
    let WireFormat {
        codec,
        sample_rate,
        channels,
        bits_per_sample,
    } = stream.format;
    let (codec, bitrate) = match codec {
        WireCodec::Pcm if bits_per_sample == 16 => (MicCodec::Pcm, 0),
        WireCodec::Opus if sample_rate >= 48_000 => (MicCodec::Opus, OPUS_MIC_BITRATE_FULLBAND),
        WireCodec::Opus if sample_rate >= 24_000 => (MicCodec::Opus, OPUS_MIC_BITRATE_SPEECH),
        WireCodec::Opus => (MicCodec::Opus, OPUS_MIC_BITRATE_NARROW),
        _ => return None,
    };
    let mut frames_per_packet = sample_rate / MIC_PACKETS_PER_SECOND;
    if codec == MicCodec::Pcm {
        while frames_per_packet.is_multiple_of(2)
            && frames_per_packet * u32::from(channels) * 2 > MAX_PCM_MIC_PAYLOAD
        {
            frames_per_packet /= 2;
        }
    }
    (frames_per_packet > 0 && channels > 0).then_some(MicFormat {
        codec,
        sample_rate,
        channels,
        frames_per_packet,
        bitrate,
    })
}

impl MicFormat {
    /// Turns what the app captured into an RTP payload and the RTP timestamp step after it.
    ///
    /// PCM arrives little-endian and leaves big-endian, counted in frames. An Opus packet
    /// leaves as it is and counts one 20 ms packet at the stream's rate: the phone clocks
    /// Opus at the negotiated rate, not at 48 kHz (480 per packet at 24 kHz; 960 there made
    /// Siri mishear). Returns `None` for empty input.
    pub fn packet(&self, data: &[u8]) -> Option<(Vec<u8>, u32)> {
        match self.codec {
            MicCodec::Pcm => {
                let pcm_be = swap16(data);
                let frames = pcm_be.len() / 2 / usize::from(self.channels.max(1));
                (frames > 0).then(|| (pcm_be, u32::try_from(frames).unwrap_or(u32::MAX)))
            }
            MicCodec::Opus => (!data.is_empty()).then(|| (data.to_vec(), self.frames_per_packet)),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use carplay_airplay::audio_format;
    use carplay_airplay::session::StreamId;

    fn stream(bit: u64, stream_type: i64, audio_type: &str) -> AudioStreamInfo {
        AudioStreamInfo {
            id: StreamId(7),
            stream_type,
            audio_type: audio_type.into(),
            format: audio_format::decode(bit).unwrap(),
            frames_per_packet: None,
            latency_ms: None,
            wants_microphone: false,
        }
    }

    #[test]
    fn pcm_plays_raw() {
        let open = playback(&stream(1 << 15, 102, "media")).unwrap();
        assert_eq!(open.mime, "audio/raw");
        assert_eq!((open.sample_rate, open.channels), (48_000, 2));
        assert_eq!(open.csd, Vec::<Vec<u8>>::new());
        assert!(open.duckable);
        // 24-bit PCM is not offered to Android.
        assert!(playback(&stream(1 << 12, 102, "media")).is_none());
    }

    #[test]
    fn aac_lc_gets_an_audio_specific_config() {
        // Bit 23: AAC-LC 48 kHz stereo.
        let open = playback(&stream(1 << 23, 102, "media")).unwrap();
        assert_eq!(open.mime, "audio/mp4a-latm");
        // Object type 2, frequency index 3 (48 kHz), 2 channels, 1024 samples.
        assert_eq!(open.csd, vec![vec![0x11, 0x90]]);
    }

    #[test]
    fn opus_gets_head_delay_and_preroll() {
        // Bit 28: Opus 16 kHz mono, as an alternate stream (never ducked).
        let open = playback(&stream(1 << 28, 101, "default")).unwrap();
        assert_eq!(open.mime, "audio/opus");
        assert_eq!(open.sample_rate, 48_000);
        assert!(!open.duckable);
        assert_eq!(open.csd.len(), 3);
        assert_eq!(&open.csd[0][..8], b"OpusHead");
        assert_eq!(open.csd[0][9], 1);
        assert_eq!(open.csd[1], [0; 8]);
        assert_eq!(open.csd[2], 80_000_000u64.to_le_bytes());
    }

    fn mic(bit: u64, audio_type: &str) -> Option<MicFormat> {
        let mut s = stream(bit, 100, audio_type);
        s.wants_microphone = true;
        microphone_format(&s)
    }

    #[test]
    fn microphone_only_for_streams_that_want_it() {
        assert_eq!(microphone_format(&stream(1 << 4, 100, "telephony")), None);
        assert_eq!(microphone_format(&stream(1 << 30, 100, "telephony")), None);
    }

    #[test]
    fn pcm_microphone_keeps_the_stream_format() {
        // Bit 4: PCM 16 kHz mono.
        let format = mic(1 << 4, "telephony").unwrap();
        assert_eq!(
            format,
            MicFormat {
                codec: MicCodec::Pcm,
                sample_rate: 16_000,
                channels: 1,
                frames_per_packet: 320,
                bitrate: 0,
            }
        );
        // 20 ms little-endian in, big-endian out, 320 frames.
        let pcm_le: Vec<u8> = (0..640).map(|i| u8::try_from(i % 256).unwrap()).collect();
        let (payload, frames) = format.packet(&pcm_le).unwrap();
        assert_eq!(frames, 320);
        assert_eq!(&payload[..4], &[1, 0, 3, 2]);
        assert_eq!(format.packet(&[]), None);
        // 48 kHz stereo PCM (bit 15) counts frames, not samples.
        let stereo = mic(1 << 15, "default").unwrap();
        assert_eq!(stereo.packet(&[0; 3840]).unwrap().1, 960);
        // At 48 kHz, 20 ms would not fit one packet: 10 ms mono (960 bytes), 5 ms stereo.
        assert_eq!(mic(1 << 14, "default").unwrap().frames_per_packet, 480);
        assert_eq!(stereo.frames_per_packet, 240);
        // 24 kHz mono still fits 20 ms (960 bytes).
        assert_eq!(mic(1 << 6, "default").unwrap().frames_per_packet, 480);
        // AAC and 24-bit PCM are never captured.
        assert_eq!(mic(1 << 23, "media"), None);
        assert_eq!(mic(1 << 12, "telephony"), None);
    }

    #[test]
    fn opus_microphone_steps_at_the_stream_rate() {
        // Bits 28, 29, 30: Opus 16, 24 and 48 kHz mono, as the Wi-Fi table offers.
        for (bit, rate, step, bitrate) in [
            (28, 16_000, 320, 32_000),
            (29, 24_000, 480, 48_000),
            (30, 48_000, 960, 64_000),
        ] {
            let format = mic(1 << bit, "speechRecognition").unwrap();
            assert_eq!(format.codec, MicCodec::Opus);
            assert_eq!((format.sample_rate, format.channels), (rate, 1));
            assert_eq!((format.frames_per_packet, format.bitrate), (step, bitrate));
            // The packet goes as it is; the timestamp advances by 20 ms at the stream's rate.
            let packet = [0x78, 0x01, 0x02];
            assert_eq!(format.packet(&packet), Some((packet.to_vec(), step)));
        }
    }

    #[test]
    fn plays_everything_the_wifi_table_offers() {
        use carplay_airplay::info::default_audio_formats;
        // Every output bit of every row (PCM 16-bit, AAC-LC, Opus) has a playback mapping.
        for entry in default_audio_formats() {
            for bit in (0..64).filter(|b| entry.output_formats & (1 << b) != 0) {
                let open = playback(&stream(1 << bit, entry.stream_type, entry.audio_type));
                assert!(open.is_some(), "bit {bit} of {}", entry.audio_type);
            }
        }
        // What the phone picks over Wi-Fi: Opus 16/24/48 kHz mono, AAC-LC 48 kHz stereo.
        for (bit, rate) in [(28, 16_000), (29, 24_000), (30, 48_000)] {
            let open = playback(&stream(1 << bit, 100, "telephony")).unwrap();
            assert_eq!(open.mime, "audio/opus");
            // MediaCodec's Opus decoder outputs 48 kHz; the header carries the input rate.
            assert_eq!((open.sample_rate, open.channels), (48_000, 1));
            assert_eq!(
                u32::from_le_bytes(open.csd[0][12..16].try_into().unwrap()),
                rate
            );
        }
        let aac = playback(&stream(1 << 23, 102, "media")).unwrap();
        assert_eq!(
            (aac.mime, aac.sample_rate, aac.channels),
            ("audio/mp4a-latm", 48_000, 2)
        );
        assert_eq!(aac.csd, vec![vec![0x11, 0x90]]);
    }

    #[test]
    fn swaps_sample_bytes() {
        assert_eq!(swap16(&[1, 2, 3, 4, 5]), [2, 1, 4, 3]);
        assert_eq!(swap16(&[]), Vec::<u8>::new());
    }
}
