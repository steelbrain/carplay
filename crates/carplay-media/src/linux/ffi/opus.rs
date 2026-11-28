//! Bindings to the libopus encoder and [`Encoder`], which owns one encoder state.

use std::ffi::{CStr, c_char, c_int};
use std::marker::{PhantomData, PhantomPinned};
use std::ptr::NonNull;

use crate::MediaError;

// From opus_defines.h.
const OPUS_OK: c_int = 0;
const OPUS_APPLICATION_VOIP: c_int = 2048;
const OPUS_SET_BITRATE_REQUEST: c_int = 4002;
const OPUS_SET_COMPLEXITY_REQUEST: c_int = 4010;

/// Largest packet asked of the encoder; RFC 6716 caps a frame at 1275 bytes.
const MAX_PACKET: usize = 1500;

#[repr(C)]
struct RawEncoder {
    _data: [u8; 0],
    _marker: PhantomData<(*mut u8, PhantomPinned)>,
}

unsafe extern "C" {
    fn opus_encoder_create(
        sample_rate: i32,
        channels: c_int,
        application: c_int,
        error: *mut c_int,
    ) -> *mut RawEncoder;
    fn opus_encoder_ctl(encoder: *mut RawEncoder, request: c_int, ...) -> c_int;
    fn opus_encode(
        encoder: *mut RawEncoder,
        pcm: *const i16,
        frame_size: c_int,
        data: *mut u8,
        max_data_bytes: i32,
    ) -> i32;
    fn opus_encoder_destroy(encoder: *mut RawEncoder);
    fn opus_strerror(error: c_int) -> *const c_char;
}

fn error_text(code: c_int) -> String {
    // SAFETY: opus_strerror returns a pointer to a static NUL-terminated string for any code.
    let text = unsafe { CStr::from_ptr(opus_strerror(code)) };
    text.to_string_lossy().into_owned()
}

fn opus_error(context: &'static str, code: c_int) -> MediaError {
    MediaError::Encoder {
        context,
        message: error_text(code),
    }
}

/// One libopus encoder in VoIP mode.
#[derive(Debug)]
pub(crate) struct Encoder {
    raw: NonNull<RawEncoder>,
    channels: usize,
    packet: Vec<u8>,
}

// SAFETY: a libopus encoder state is plain memory with no thread affinity; every call takes
// `&mut self`, so it is never used from two threads at once.
unsafe impl Send for Encoder {}

impl Encoder {
    /// Creates an encoder. `sample_rate` must be 8, 12, 16, 24 or 48 kHz and `channels` 1 or
    /// 2 (libopus checks both).
    pub(crate) fn new(sample_rate: u32, channels: u8, bitrate: i32) -> Result<Self, MediaError> {
        let rate = i32::try_from(sample_rate)
            .map_err(|_| MediaError::InvalidAudioFormat(format!("sample rate {sample_rate}")))?;
        let mut error: c_int = OPUS_OK;
        // SAFETY: plain values and a valid out-pointer; libopus allocates the state and
        // returns null with `error` set on failure.
        let raw = unsafe {
            opus_encoder_create(
                rate,
                c_int::from(channels),
                OPUS_APPLICATION_VOIP,
                &raw mut error,
            )
        };
        let raw = match NonNull::new(raw) {
            Some(raw) if error == OPUS_OK => raw,
            _ => return Err(opus_error("create", error)),
        };
        let mut encoder = Self {
            raw,
            channels: usize::from(channels),
            packet: vec![0; MAX_PACKET],
        };
        encoder.ctl("bitrate", OPUS_SET_BITRATE_REQUEST, bitrate)?;
        // Complexity 8 of 10: the quality of 10 at a fraction of the CPU for 20 ms voice.
        encoder.ctl("complexity", OPUS_SET_COMPLEXITY_REQUEST, 8)?;
        Ok(encoder)
    }

    fn ctl(&mut self, context: &'static str, request: c_int, value: i32) -> Result<(), MediaError> {
        // SAFETY: `raw` is a live encoder; both requests take exactly one opus_int32 argument.
        let code = unsafe { opus_encoder_ctl(self.raw.as_ptr(), request, value) };
        if code == OPUS_OK {
            Ok(())
        } else {
            Err(opus_error(context, code))
        }
    }

    /// Encodes one frame of interleaved samples (`frame_size * channels` of them, where the
    /// frame is 2.5, 5, 10, 20, 40 or 60 ms) and returns the packet.
    pub(crate) fn encode(&mut self, pcm: &[i16]) -> Result<&[u8], MediaError> {
        let frame_size = c_int::try_from(pcm.len() / self.channels.max(1))
            .map_err(|_| MediaError::InvalidAudioFormat("Opus frame too long".to_owned()))?;
        let capacity = i32::try_from(self.packet.len()).unwrap_or(i32::MAX);
        // SAFETY: `raw` is a live encoder; `pcm` holds `frame_size * channels` samples (the
        // length was derived from it) and `packet` is writable for `capacity` bytes.
        let written = unsafe {
            opus_encode(
                self.raw.as_ptr(),
                pcm.as_ptr(),
                frame_size,
                self.packet.as_mut_ptr(),
                capacity,
            )
        };
        let len = usize::try_from(written).map_err(|_| opus_error("encode", written))?;
        Ok(&self.packet[..len])
    }
}

impl Drop for Encoder {
    fn drop(&mut self) {
        // SAFETY: `raw` came from opus_encoder_create and is destroyed exactly once.
        unsafe { opus_encoder_destroy(self.raw.as_ptr()) };
    }
}
