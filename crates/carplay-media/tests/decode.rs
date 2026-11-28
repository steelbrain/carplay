//! Decoder tests against small clips made with the `ffmpeg` CLI (FFmpeg 9.0.2):
//!
//! ```text
//! ffmpeg -f lavfi -i testsrc2=size=256x144:rate=30 -frames:v 12 -c:v libx264 \
//!   -profile:v baseline -pix_fmt yuv420p -preset veryfast -crf 32 -g 30 -bf 0 \
//!   -f h264 testsrc2_256x144.h264
//! ffmpeg -f lavfi -i testsrc2=size=256x144:rate=30 -frames:v 12 -c:v libx265 \
//!   -profile:v main -pix_fmt yuv420p -preset veryfast -crf 32 \
//!   -x265-params "log-level=error:bframes=0:keyint=30" -f hevc testsrc2_256x144.hevc
//! ffmpeg -f lavfi -i sine=frequency=1000:sample_rate=44100:duration=0.5 -ac 2 \
//!   -c:a aac -b:a 64k -f adts sine1k_44100_stereo.aac
//! ffmpeg -f lavfi -i sine=frequency=1000:sample_rate=24000:duration=0.5 -ac 1 \
//!   -c:a libopus -b:a 24k -frame_duration 20 -application voip -f ogg sine1k_24000_mono.opus
//! ```
//!
//! This FFmpeg build has no AAC-ELD encoder, so `sine1k_48000_stereo.eld` comes from
//! libfdk-aac through `fixtures/make_eld.c` (build and usage in that file).
//!
//! The ADTS and Ogg framing is stripped here so the decoders see what CarPlay sends: one raw
//! access unit or packet at a time, with the decoder header built by this crate.
#![cfg(target_os = "linux")]
#![allow(clippy::cast_precision_loss)]

mod common;

use carplay_media::{
    AudioCodec, AudioDecoder, AudioFormat, MediaError, OpusEncoder, PixelFormat, VideoCodec,
    VideoDecoder, audio_specific_config, h264, hevc, libavcodec_version,
};
use common::{adts_frames, estimate_frequency, length_records, ogg_packets, rms};

const H264_CLIP: &[u8] = include_bytes!("fixtures/testsrc2_256x144.h264");
const HEVC_CLIP: &[u8] = include_bytes!("fixtures/testsrc2_256x144.hevc");
const AAC_CLIP: &[u8] = include_bytes!("fixtures/sine1k_44100_stereo.aac");
const OPUS_CLIP: &[u8] = include_bytes!("fixtures/sine1k_24000_mono.opus");
const ELD_CLIP: &[u8] = include_bytes!("fixtures/sine1k_48000_stereo.eld");
const ALAC_CLIP: &[u8] = include_bytes!("fixtures/sine1k_44100_stereo_s24.alac");

#[test]
fn links_a_supported_libavcodec() {
    let (major, _, _) = libavcodec_version();
    assert!(major >= 58, "libavcodec {major}");
}

fn decode_clip(codec: VideoCodec, config: &[u8], access_units: &[Vec<u8>]) {
    let mut decoder = VideoDecoder::new(codec, config).unwrap();
    assert_eq!(decoder.nal_length_size(), 4);
    let mut pictures = 0;
    for au in access_units {
        let Some(picture) = decoder.decode(au).unwrap() else {
            continue;
        };
        pictures += 1;
        assert_eq!((picture.width, picture.height), (256, 144));
        assert_eq!(picture.format, PixelFormat::Yuv420p);
        assert_eq!(picture.plane_size(1), (128, 72));
        // testsrc2 is a busy, colourful pattern: luma must vary a lot.
        let samples: Vec<u8> = (0..144)
            .step_by(8)
            .flat_map(|y| (0..256).step_by(8).map(move |x| (x, y)))
            .map(|(x, y)| picture.luma(x, y).unwrap())
            .collect();
        let min = samples.iter().min().copied().unwrap();
        let max = samples.iter().max().copied().unwrap();
        assert!(max - min > 100, "luma range {min}..{max}");
    }
    // Low-delay decoding: every access unit yields its picture immediately.
    assert_eq!(pictures, access_units.len());
    assert!(decoder.finish().unwrap().is_none());
}

#[test]
fn decodes_h264_clip() {
    let stream = h264::annexb_to_avcc(H264_CLIP).unwrap();
    assert_eq!(stream.access_units.len(), 12);
    assert!(h264::is_keyframe(&stream.access_units[0], 4));
    decode_clip(VideoCodec::H264, &stream.config, &stream.access_units);
}

#[test]
fn decodes_hevc_clip() {
    let stream = hevc::annexb_to_hvcc(HEVC_CLIP).unwrap();
    assert_eq!(stream.access_units.len(), 12);
    assert!(hevc::is_keyframe(&stream.access_units[0], 4));
    let config = hevc::HevcDecoderConfig::parse(&stream.config).unwrap();
    assert_eq!(config.profile_idc(), 1, "Main profile");
    decode_clip(VideoCodec::Hevc, &stream.config, &stream.access_units);
}

#[test]
fn rejects_bad_video_input() {
    let stream = h264::annexb_to_avcc(H264_CLIP).unwrap();
    assert!(matches!(
        VideoDecoder::new(VideoCodec::H264, &stream.config[..5]),
        Err(MediaError::InvalidVideo(_))
    ));
    // An avcC is not an hvcC.
    assert!(VideoDecoder::new(VideoCodec::Hevc, &stream.config).is_err());

    let mut decoder = VideoDecoder::new(VideoCodec::H264, &stream.config).unwrap();
    // Broken length prefix: rejected before reaching libavcodec.
    assert!(matches!(
        decoder.decode(&[0, 0, 0, 9, 0x65]),
        Err(MediaError::InvalidVideo(_))
    ));
    // Garbage slices with valid framing must not crash; errors or no picture are fine.
    for seed in 0u8..32 {
        let junk: Vec<u8> = (0..200u8)
            .map(|i| i.wrapping_mul(31).wrapping_add(seed))
            .collect();
        let mut au = vec![0, 0, 0, 200];
        au.extend_from_slice(&junk);
        au[4] = 0x65; // claim to be an IDR slice
        let _ = decoder.decode(&au);
    }
    // After a flush the real stream decodes again.
    decoder.flush();
    assert!(decoder.decode(&stream.access_units[0]).unwrap().is_some());
}

#[test]
fn decodes_aac_lc_with_built_config() {
    let frames = adts_frames(AAC_CLIP);
    assert!(frames.len() > 20);
    // The encoder's own ADTS signalling must agree with the format we build the
    // AudioSpecificConfig from: AAC LC, 44.1 kHz, stereo.
    for frame in &frames {
        assert_eq!(frame.object_type, 2);
        assert_eq!(frame.sampling_index, 4);
        assert_eq!(frame.channel_config, 2);
    }
    let format = AudioFormat {
        codec: AudioCodec::AacLc,
        sample_rate: 44_100,
        channels: 2,
        frames_per_packet: 1024,
    };
    let mut decoder = AudioDecoder::new(format).unwrap();
    let mut pcm = Vec::new();
    for frame in &frames {
        let info = decoder.decode(frame.payload, &mut pcm).unwrap();
        assert_eq!((info.sample_rate, info.channels), (44_100, 2));
    }
    let per_channel = pcm.len() / 2;
    // 0.5 s plus encoder priming and padding.
    assert!(
        (22_050..=22_050 + 3 * 1024).contains(&per_channel),
        "{per_channel}"
    );
    let freq = estimate_frequency(&pcm, 2, 44_100);
    assert!((freq - 1000.0).abs() < 20.0, "estimated {freq} Hz");
    assert!(rms(&pcm) > 0.03);
}

#[test]
fn decodes_opus_with_built_header() {
    let packets = ogg_packets(OPUS_CLIP);
    assert!(packets[0].starts_with(b"OpusHead"));
    assert!(packets[1].starts_with(b"OpusTags"));
    let audio = &packets[2..];
    assert!(audio.len() >= 25, "{} packets", audio.len());
    let format = AudioFormat {
        codec: AudioCodec::Opus,
        sample_rate: 24_000,
        channels: 1,
        frames_per_packet: 480,
    };
    let mut decoder = AudioDecoder::new(format).unwrap();
    let mut pcm = Vec::new();
    for packet in audio {
        let info = decoder.decode(packet, &mut pcm).unwrap();
        assert_eq!((info.sample_rate, info.channels), (48_000, 1));
    }
    // 20 ms packets decode to 960 samples at 48 kHz.
    assert_eq!(pcm.len(), audio.len() * 960);
    let freq = estimate_frequency(&pcm, 1, 48_000);
    assert!((freq - 1000.0).abs() < 20.0, "estimated {freq} Hz");
    assert!(rms(&pcm) > 0.03);
}

#[test]
fn decodes_aac_eld_with_built_config() {
    let records = length_records(ELD_CLIP);
    // The encoder's own AudioSpecificConfig matches the one built from the stream parameters.
    assert_eq!(
        records[0],
        audio_specific_config(39, 48_000, 2, 480).unwrap()
    );
    let format = AudioFormat {
        codec: AudioCodec::AacEld,
        sample_rate: 48_000,
        channels: 2,
        frames_per_packet: 480,
    };
    let mut decoder = AudioDecoder::new(format).unwrap();
    let mut pcm = Vec::new();
    for frame in &records[1..] {
        let info = decoder.decode(frame, &mut pcm).unwrap();
        assert_eq!((info.sample_rate, info.channels), (48_000, 2));
    }
    assert_eq!(pcm.len(), (records.len() - 1) * 480 * 2);
    let freq = estimate_frequency(&pcm, 2, 48_000);
    assert!((freq - 1000.0).abs() < 20.0, "estimated {freq} Hz");
    assert!(rms(&pcm) > 0.03);
}

#[test]
#[expect(
    clippy::cast_possible_truncation,
    reason = "24-bit samples scaled to -1..1 are exact in f32"
)]
fn decodes_24_bit_alac_losslessly_with_built_config() {
    let records = length_records(ALAC_CLIP);
    let format = AudioFormat {
        codec: AudioCodec::Alac24,
        sample_rate: 44_100,
        channels: 2,
        frames_per_packet: 4096,
    };
    let built = format.decoder_config().unwrap().unwrap();
    // Same layout as the encoder's own atom. The encoder writes 0 for the maximum run and
    // fills in the frame size and bit rate it measured; every other field matches.
    let encoder = records[0];
    assert_eq!(built.len(), encoder.len());
    assert_eq!(built[..22], encoder[..22]);
    assert_eq!(built[32..], encoder[32..]);

    let mut decoder = AudioDecoder::new(format).unwrap();
    let mut pcm = Vec::new();
    for packet in &records[1..] {
        let info = decoder.decode(packet, &mut pcm).unwrap();
        assert_eq!((info.sample_rate, info.channels), (44_100, 2));
    }
    assert_eq!(pcm.len(), 22_050 * 2);
    // Lossless and kept at 24 bits: every sample is exactly the encoder's input.
    for (index, frame) in pcm.as_chunks::<2>().0.iter().enumerate() {
        let t = index as f64 / 44_100.0;
        let input = ((2.0 * std::f64::consts::PI * 1000.0 * t).sin() * f64::from(1 << 23) / 8.0)
            .round_ties_even();
        let expected = (input / f64::from(1 << 23)) as f32;
        assert_eq!(*frame, [expected, expected], "sample {index}");
    }
}

#[test]
#[expect(
    clippy::cast_possible_truncation,
    reason = "sine samples at 1/4 of full scale fit in i16"
)]
fn opus_microphone_frames_round_trip() {
    // What the phone picks for Siri (24 kHz) and calls (48 kHz): mono, 20 ms packets.
    for rate in [24_000u32, 48_000] {
        let mut encoder = OpusEncoder::new(rate, 1).unwrap();
        assert_eq!(encoder.frame_samples(), rate / 50);
        let mut decoder = AudioDecoder::new(AudioFormat {
            codec: AudioCodec::Opus,
            sample_rate: rate,
            channels: 1,
            frames_per_packet: rate / 50,
        })
        .unwrap();
        let mut pcm = Vec::new();
        let frame = rate as usize / 50;
        for packet_index in 0..50 {
            let samples: Vec<i16> = (0..frame)
                .map(|i| {
                    let t = (packet_index * frame + i) as f64 / f64::from(rate);
                    ((2.0 * std::f64::consts::PI * 1000.0 * t).sin() * 8192.0) as i16
                })
                .collect();
            let packet = encoder.encode(&samples).unwrap().to_vec();
            assert!(
                !packet.is_empty() && packet.len() < 400,
                "{} bytes",
                packet.len()
            );
            decoder.decode(&packet, &mut pcm).unwrap();
        }
        // One second of audio, decoded at Opus's 48 kHz output rate.
        assert_eq!(pcm.len(), 48_000);
        let freq = estimate_frequency(&pcm, 1, 48_000);
        assert!(
            (freq - 1000.0).abs() < 20.0,
            "{rate} Hz: estimated {freq} Hz"
        );
        assert!(rms(&pcm) > 0.1, "{rate} Hz");
        // A frame of the wrong length is refused.
        assert!(encoder.encode(&[0; 100]).is_err());
    }
    assert!(OpusEncoder::new(44_100, 1).is_err());
}

#[test]
fn opens_alac_decoders() {
    for (codec, rate, channels, frames) in [
        (AudioCodec::Alac16, 44_100, 2, 352),
        (AudioCodec::Alac24, 48_000, 2, 352),
        (AudioCodec::Alac16, 48_000, 1, 4096),
    ] {
        let format = AudioFormat {
            codec,
            sample_rate: rate,
            channels,
            frames_per_packet: frames,
        };
        AudioDecoder::new(format).unwrap_or_else(|e| panic!("{codec:?} {rate}/{channels}: {e}"));
    }
}

#[test]
fn opens_aac_eld_decoders() {
    // libavcodec accepts the AudioSpecificConfigs built for other ELD layouts CarPlay uses.
    for (rate, channels, frames) in [
        (44_100, 2, 480),
        (48_000, 2, 480),
        (16_000, 1, 480),
        (24_000, 1, 512),
    ] {
        let format = AudioFormat {
            codec: AudioCodec::AacEld,
            sample_rate: rate,
            channels,
            frames_per_packet: frames,
        };
        AudioDecoder::new(format).unwrap_or_else(|e| panic!("{rate}/{channels}/{frames}: {e}"));
    }
}

#[test]
fn passes_pcm_through() {
    let format = AudioFormat {
        codec: AudioCodec::PcmS16Be,
        sample_rate: 48_000,
        channels: 2,
        frames_per_packet: 480,
    };
    let mut decoder = AudioDecoder::new(format).unwrap();
    let mut pcm = Vec::new();
    decoder
        .decode(&[0x7F, 0xFF, 0x80, 0x00, 0x00], &mut pcm)
        .unwrap();
    let s16 = |v: i16| f32::from(v) / 32_768.0;
    assert_eq!(pcm, [s16(i16::MAX), -1.0]);
    decoder.decode(&[0x01, 0x00, 0x02], &mut pcm).unwrap();
    assert_eq!(pcm, [s16(i16::MAX), -1.0, s16(1), s16(2)]);
}
