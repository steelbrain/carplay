//! `CARPLAY_VIDEO_DUMP=FILE` (for developers): writes the phone's video, as received and
//! decrypted, to FILE as an Annex-B elementary stream (H.264 or HEVC, whichever the phone
//! sends), so `ffprobe` or `ffmpeg` can show what arrived. Each configuration's parameter
//! sets, then each frame's NAL units, each after a start code. Off unless the variable is
//! set; a write error turns it off.

use std::fs::File;
use std::io::{BufWriter, Write as _};

use carplay_airplay::screen::Codec;
use carplay_media::{h264, h264::AvcDecoderConfig, hevc, hevc::HevcDecoderConfig, nal};
use tracing::{info, warn};

/// The variable naming the file.
pub const VARIABLE: &str = "CARPLAY_VIDEO_DUMP";

const START_CODE: [u8; 4] = [0, 0, 0, 1];

/// Writes the video to the file named by [`VARIABLE`], if set.
#[derive(Debug)]
pub struct VideoDump {
    out: Option<BufWriter<File>>,
    /// NAL length prefix size of the frames, from the last configuration.
    nal_length_size: u8,
    /// Codec of the frames, from the last configuration.
    codec: Codec,
    frames: u64,
}

impl VideoDump {
    /// Opens the file named by [`VARIABLE`] (truncating it), or does nothing.
    pub fn from_env() -> Self {
        let out = std::env::var_os(VARIABLE).and_then(|path| match File::create(&path) {
            Ok(file) => {
                info!(path = %path.to_string_lossy(), "writing the phone's video");
                Some(BufWriter::new(file))
            }
            Err(err) => {
                warn!(path = %path.to_string_lossy(), %err, "cannot write the video dump");
                None
            }
        });
        Self {
            out,
            nal_length_size: 4,
            codec: Codec::H264,
            frames: 0,
        }
    }

    /// A configuration record (`avcC` or `hvcC`): its parameter sets.
    pub fn config(&mut self, codec: Codec, record: &[u8]) {
        if self.out.is_none() {
            return;
        }
        let parsed = match codec {
            Codec::H264 => AvcDecoderConfig::parse(record)
                .map(|c| (c.nal_length_size, [c.sps, c.pps].concat())),
            Codec::Hevc => HevcDecoderConfig::parse(record)
                .map(|c| (c.nal_length_size, [c.vps, c.sps, c.pps].concat())),
        };
        match parsed {
            Ok((size, sets)) => {
                info!(
                    ?codec,
                    nal_length_size = size,
                    parameter_sets = sets.len(),
                    record = %hex(record),
                    "video dump: configuration"
                );
                self.nal_length_size = size;
                self.codec = codec;
                self.write(sets.iter().map(Vec::as_slice));
            }
            Err(err) => warn!(%err, record = %hex(record), "video dump: configuration not parsed"),
        }
    }

    /// A frame (length-prefixed NAL units).
    pub fn frame(&mut self, data: &[u8]) {
        if self.out.is_none() {
            return;
        }
        self.frames += 1;
        let nals: Vec<&[u8]> = nal::length_prefixed(data, self.nal_length_size)
            .filter_map(Result::ok)
            .collect();
        if self.frames <= 5 || self.frames.is_power_of_two() {
            let types = nal_types(self.codec, &nals);
            info!(
                frame = self.frames,
                bytes = data.len(),
                nal_types = ?types,
                head = %hex(&data[..data.len().min(16)]),
                "video dump: frame"
            );
        }
        self.write(nals);
    }

    fn write<'a>(&mut self, nals: impl IntoIterator<Item = &'a [u8]>) {
        let Some(out) = self.out.as_mut() else {
            return;
        };
        let result = nals
            .into_iter()
            .try_for_each(|nal| out.write_all(&START_CODE).and_then(|()| out.write_all(nal)))
            .and_then(|()| out.flush());
        if let Err(err) = result {
            warn!(%err, "video dump stopped");
            self.out = None;
        }
    }
}

/// The `nal_unit_type` of each NAL unit (its header differs between the codecs).
fn nal_types(codec: Codec, nals: &[&[u8]]) -> Vec<u8> {
    let nal_type = match codec {
        Codec::H264 => h264::nal_unit_type,
        Codec::Hevc => hevc::nal_unit_type,
    };
    nals.iter().filter_map(|nal| nal_type(nal)).collect()
}

fn hex(bytes: &[u8]) -> String {
    use std::fmt::Write as _;
    bytes.iter().fold(String::new(), |mut s, b| {
        let _ = write!(s, "{b:02x}");
        s
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn nal_types_follow_the_codec() {
        // H.264 SPS, PPS, IDR slice.
        let avc: [&[u8]; 3] = [&[0x67, 0x64], &[0x68, 0xee], &[0x65, 0x88]];
        assert_eq!(nal_types(Codec::H264, &avc), [7, 8, 5]);
        // HEVC VPS, SPS, PPS, IDR_W_RADL: the type sits one bit higher.
        let hevc: [&[u8]; 4] = [&[0x40, 0x01], &[0x42, 0x01], &[0x44, 0x01], &[0x26, 0x01]];
        assert_eq!(nal_types(Codec::Hevc, &hevc), [32, 33, 34, 19]);
        assert_eq!(nal_types(Codec::Hevc, &[&[]]), Vec::<u8>::new());
    }
}
