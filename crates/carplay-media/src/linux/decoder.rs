//! Safe video and audio decoders over the libavcodec shim.

use crate::frame::VideoFrameView;
use crate::linux::ffi::avshim::{Codec, Decoder, Frame, Progress, VideoFrame};
use crate::{AudioCodec, AudioFormat, MediaError, VideoCodec, nal, pcm};

/// Decodes an H.264 or HEVC screen stream into pictures, with no reordering delay.
///
/// Feed it the same data the UI gets: a configuration record, then length-prefixed access
/// units. `run_ui` uses one internally; it is public for tests and tools that need decoded
/// pictures without a window.
#[derive(Debug)]
pub struct VideoDecoder {
    inner: Decoder,
    codec: VideoCodec,
    config: Vec<u8>,
    nal_length_size: u8,
}

impl VideoDecoder {
    /// Opens a decoder for `codec` with its configuration record (`avcC` or `hvcC`).
    pub fn new(codec: VideoCodec, config: &[u8]) -> Result<Self, MediaError> {
        let nal_length_size = codec.nal_length_size(config)?;
        let shim_codec = match codec {
            VideoCodec::H264 => Codec::H264,
            VideoCodec::Hevc => Codec::Hevc,
        };
        // 0 = FFmpeg picks the slice thread count. Frame threads are never used (latency).
        let inner = Decoder::new(shim_codec, config, 0, None)?;
        Ok(Self {
            inner,
            codec,
            config: config.to_vec(),
            nal_length_size,
        })
    }

    /// The codec being decoded.
    pub fn codec(&self) -> VideoCodec {
        self.codec
    }

    /// The configuration record the decoder was opened with.
    pub fn config(&self) -> &[u8] {
        &self.config
    }

    /// Size of the NAL length prefix expected in access units.
    pub fn nal_length_size(&self) -> u8 {
        self.nal_length_size
    }

    /// Decodes one access unit and returns the newest picture it produced, if any. A
    /// malformed access unit is rejected before it reaches the decoder.
    pub fn decode(&mut self, access_unit: &[u8]) -> Result<Option<VideoFrameView<'_>>, MediaError> {
        nal::validate_length_prefixed(access_unit, self.nal_length_size)?;
        let mut got = false;
        match self.inner.send(access_unit)? {
            Progress::Done => {}
            Progress::Again => {
                got |= drain(&mut self.inner)?;
                if self.inner.send(access_unit)? != Progress::Done {
                    return Err(MediaError::Decoder {
                        context: "send",
                        message: "decoder did not accept input after draining".to_owned(),
                    });
                }
            }
            Progress::Eof => {
                return Err(MediaError::Decoder {
                    context: "send",
                    message: "decoder was already drained; flush it first".to_owned(),
                });
            }
        }
        got |= drain(&mut self.inner)?;
        self.picture(got)
    }

    /// Takes the picture the last [`VideoDecoder::decode`] returned out of the decoder, as a
    /// frame of its own: it stays valid while decoding goes on, on any thread, so the window
    /// uploads it from where libavcodec decoded it.
    pub(crate) fn take_picture(&mut self) -> Result<Option<VideoFrame>, MediaError> {
        self.inner.take_video()
    }

    /// Signals end of stream and returns the last picture still buffered, if any. Call
    /// [`VideoDecoder::flush`] before decoding again.
    pub fn finish(&mut self) -> Result<Option<VideoFrameView<'_>>, MediaError> {
        self.inner.send_eof()?;
        let got = drain(&mut self.inner)?;
        self.picture(got)
    }

    /// Drops buffered data, e.g. after a stream discontinuity. The next access unit should
    /// be a keyframe.
    pub fn flush(&mut self) {
        self.inner.flush();
    }

    fn picture(&self, got: bool) -> Result<Option<VideoFrameView<'_>>, MediaError> {
        if !got {
            return Ok(None);
        }
        match self.inner.current()? {
            Some(Frame::Video(view)) => Ok(Some(view)),
            Some(Frame::Audio(_)) => Err(MediaError::Decoder {
                context: "frame",
                message: "video decoder returned audio".to_owned(),
            }),
            None => Ok(None),
        }
    }
}

/// Receives frames until the decoder wants more input; returns whether any arrived.
fn drain(decoder: &mut Decoder) -> Result<bool, MediaError> {
    let mut got = false;
    loop {
        match decoder.receive()? {
            Progress::Done => got = true,
            Progress::Again | Progress::Eof => return Ok(got),
        }
    }
}

/// Sample rate and channel count of decoded PCM.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PcmInfo {
    /// Samples per second.
    pub sample_rate: u32,
    /// Interleaved channels.
    pub channels: u8,
}

/// Decodes one audio stream (AAC LC, AAC ELD, Opus, Apple Lossless, or 16/24-bit PCM) to
/// interleaved float samples in `-1.0..=1.0`, keeping the source's full resolution.
#[derive(Debug)]
pub struct AudioDecoder {
    format: AudioFormat,
    inner: Option<Decoder>,
    carry: Vec<u8>,
}

impl AudioDecoder {
    /// Opens a decoder; AAC, Opus and ALAC get the AudioSpecificConfig, OpusHead or `alac`
    /// atom built from `format`.
    pub fn new(format: AudioFormat) -> Result<Self, MediaError> {
        let config = format.decoder_config()?.unwrap_or_default();
        let audio = (format.output_sample_rate(), format.channels);
        let inner = match format.codec {
            AudioCodec::PcmS16Le | AudioCodec::PcmS16Be | AudioCodec::PcmS24Be => None,
            AudioCodec::AacLc | AudioCodec::AacEld => {
                Some(Decoder::new(Codec::Aac, &config, 1, Some(audio))?)
            }
            AudioCodec::Opus => Some(Decoder::new(Codec::Opus, &config, 1, Some(audio))?),
            AudioCodec::Alac16 | AudioCodec::Alac24 => {
                Some(Decoder::new(Codec::Alac, &config, 1, Some(audio))?)
            }
        };
        Ok(Self {
            format,
            inner,
            carry: Vec::new(),
        })
    }

    /// The stream format.
    pub fn format(&self) -> AudioFormat {
        self.format
    }

    /// Decodes one packet (or a chunk of PCM), appending interleaved samples to `out`, and
    /// returns their rate and channel count. A packet may produce no samples.
    pub fn decode(&mut self, packet: &[u8], out: &mut Vec<f32>) -> Result<PcmInfo, MediaError> {
        let mut info = PcmInfo {
            sample_rate: self.format.output_sample_rate(),
            channels: self.format.channels,
        };
        let Some(decoder) = self.inner.as_mut() else {
            let layout = pcm::PcmLayout {
                bytes_per_sample: self.format.codec.pcm_bytes_per_sample().unwrap_or(2),
                big_endian: self.format.codec != AudioCodec::PcmS16Le,
            };
            pcm::append_pcm(
                packet,
                layout,
                self.format.bytes_per_frame(),
                &mut self.carry,
                out,
            );
            return Ok(info);
        };
        if packet.is_empty() {
            return Ok(info);
        }
        if decoder.send(packet)? == Progress::Again {
            receive_all(decoder, out, &mut info)?;
            decoder.send(packet)?;
        }
        receive_all(decoder, out, &mut info)?;
        Ok(info)
    }

    /// Drops buffered input and output (after a flush of the stream).
    pub fn reset(&mut self) {
        if let Some(decoder) = self.inner.as_mut() {
            decoder.flush();
        }
        self.carry.clear();
    }
}

fn receive_all(
    decoder: &mut Decoder,
    out: &mut Vec<f32>,
    info: &mut PcmInfo,
) -> Result<(), MediaError> {
    loop {
        match decoder.receive()? {
            Progress::Again | Progress::Eof => return Ok(()),
            Progress::Done => {}
        }
        match decoder.current()? {
            Some(Frame::Audio(frame)) => {
                info.sample_rate = frame.sample_rate;
                info.channels = frame.channels;
                frame.append_to(out);
            }
            Some(Frame::Video(_)) => {
                return Err(MediaError::Decoder {
                    context: "frame",
                    message: "audio decoder returned video".to_owned(),
                });
            }
            None => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::h264;

    const CLIP: &[u8] = include_bytes!("../../tests/fixtures/testsrc2_256x144.h264");

    /// A checksum of the visible samples of a picture.
    fn checksum(view: &VideoFrameView<'_>) -> u64 {
        let mut sum = 0u64;
        for plane in 0..3 {
            let (row_bytes, rows) = view.plane_size(plane);
            for row in 0..rows {
                let start = row * view.strides[plane];
                for &byte in &view.planes[plane][start..start + row_bytes] {
                    sum = sum.wrapping_mul(31).wrapping_add(u64::from(byte));
                }
            }
        }
        sum
    }

    /// A picture taken out of the decoder stays as it was decoded while the decoder goes on
    /// decoding, after the decoder is gone, and on another thread.
    #[test]
    fn a_taken_picture_outlives_the_decoding_after_it() {
        let stream = h264::annexb_to_avcc(CLIP).unwrap();
        let mut decoder = VideoDecoder::new(VideoCodec::H264, &stream.config).unwrap();
        let mut taken = Vec::new();
        for unit in &stream.access_units {
            let Some(sum) = decoder.decode(unit).unwrap().map(|view| checksum(&view)) else {
                continue;
            };
            let picture = decoder.take_picture().unwrap().unwrap();
            assert_eq!(checksum(&picture.view().unwrap()), sum);
            // Taken: the decoder has no current picture left to give.
            assert!(decoder.take_picture().unwrap().is_none());
            taken.push((picture, sum));
        }
        assert!(taken.len() > 2, "{} pictures", taken.len());
        assert!(taken.windows(2).any(|pair| pair[0].1 != pair[1].1));
        for (picture, sum) in &taken {
            assert_eq!(checksum(&picture.view().unwrap()), *sum);
        }
        drop(decoder);
        std::thread::spawn(move || {
            for (picture, sum) in &taken {
                assert_eq!(checksum(&picture.view().unwrap()), *sum);
            }
        })
        .join()
        .unwrap();
    }
}
