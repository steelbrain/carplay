//! Bindings to the libavcodec shim (`csrc/avshim.h`) and [`Decoder`], which owns one shim
//! decoder and hands out frame views borrowed from it.

use std::ffi::{CStr, c_char, c_int};
use std::fmt;
use std::marker::{PhantomData, PhantomPinned};
use std::ptr::{self, NonNull};

use crate::MediaError;
use crate::frame::{
    AudioFrameView, ColorSpace, PixelFormat, SampleFormat, VideoFrameView, plane_size,
};

// Mirrors of the constants in csrc/avshim.h.
const CPM_OK: c_int = 0;
const CPM_AGAIN: c_int = 1;
const CPM_EOF: c_int = 2;
const CPM_CODEC_H264: i32 = 1;
const CPM_CODEC_AAC: i32 = 2;
const CPM_CODEC_HEVC: i32 = 3;
const CPM_CODEC_OPUS: i32 = 4;
const CPM_CODEC_ALAC: i32 = 5;
const CPM_KIND_VIDEO: i32 = 1;
const CPM_KIND_AUDIO: i32 = 2;
const CPM_PIX_YUV420P: i32 = 1;
const CPM_PIX_NV12: i32 = 2;
const CPM_SAMPLE_S16: i32 = 1;
const CPM_SAMPLE_S32: i32 = 2;
const CPM_SAMPLE_F32: i32 = 3;
const CPM_SAMPLE_F64: i32 = 4;
const CPM_CSP_BT601: i32 = 1;
const CPM_CSP_BT709: i32 = 2;
const CPM_MAX_PLANES: usize = 8;

/// `cpm_frame` from avshim.h.
#[repr(C)]
struct RawFrame {
    kind: i32,
    format: i32,
    width: i32,
    height: i32,
    full_range: i32,
    colorspace: i32,
    sample_rate: i32,
    channels: i32,
    nb_samples: i32,
    planar: i32,
    nb_planes: i32,
    data: [*const u8; CPM_MAX_PLANES],
    linesize: [i32; CPM_MAX_PLANES],
}

impl RawFrame {
    fn empty() -> Self {
        Self {
            kind: 0,
            format: 0,
            width: 0,
            height: 0,
            full_range: 0,
            colorspace: 0,
            sample_rate: 0,
            channels: 0,
            nb_samples: 0,
            planar: 0,
            nb_planes: 0,
            data: [ptr::null(); CPM_MAX_PLANES],
            linesize: [0; CPM_MAX_PLANES],
        }
    }
}

/// Opaque `cpm_decoder`.
#[repr(C)]
struct RawDecoder {
    _opaque: [u8; 0],
    _marker: PhantomData<(*mut u8, PhantomPinned)>,
}

/// Opaque `cpm_video`.
#[repr(C)]
struct RawVideo {
    _opaque: [u8; 0],
    _marker: PhantomData<(*mut u8, PhantomPinned)>,
}

unsafe extern "C" {
    fn cpm_decoder_create(
        codec: i32,
        extradata: *const u8,
        extradata_len: usize,
        threads: i32,
        sample_rate: i32,
        channels: i32,
        out: *mut *mut RawDecoder,
    ) -> c_int;
    fn cpm_decoder_send(dec: *mut RawDecoder, data: *const u8, len: usize) -> c_int;
    fn cpm_decoder_send_eof(dec: *mut RawDecoder) -> c_int;
    fn cpm_decoder_receive(dec: *mut RawDecoder) -> c_int;
    fn cpm_decoder_current(dec: *const RawDecoder, out: *mut RawFrame) -> c_int;
    fn cpm_decoder_take_video(dec: *mut RawDecoder, out: *mut *mut RawVideo) -> c_int;
    fn cpm_video_describe(video: *const RawVideo, out: *mut RawFrame) -> c_int;
    fn cpm_video_free(video: *mut RawVideo);
    fn cpm_decoder_flush(dec: *mut RawDecoder);
    fn cpm_decoder_destroy(dec: *mut RawDecoder);
    fn cpm_strerror(err: c_int, buf: *mut c_char, len: usize);
    fn cpm_avcodec_version() -> u32;
}

/// Codec of a [`Decoder`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Codec {
    /// H.264; extradata is an AVCDecoderConfigurationRecord.
    H264,
    /// HEVC; extradata is an HEVCDecoderConfigurationRecord.
    Hevc,
    /// AAC (LC, ELD, ...); extradata is an AudioSpecificConfig.
    Aac,
    /// Opus; extradata is an OpusHead.
    Opus,
    /// Apple Lossless; extradata is the 36-byte `alac` atom.
    Alac,
}

/// Outcome of a send or receive call that did not fail.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Progress {
    /// The packet was accepted, or a frame was received.
    Done,
    /// Send: output must be drained first. Receive: more input is needed.
    Again,
    /// The decoder is fully drained.
    Eof,
}

/// A decoded frame borrowed from its [`Decoder`].
#[derive(Debug, Clone, Copy)]
pub(crate) enum Frame<'a> {
    Video(VideoFrameView<'a>),
    Audio(AudioFrameView<'a>),
}

/// Owns one `cpm_decoder`.
pub(crate) struct Decoder {
    raw: NonNull<RawDecoder>,
    codec: Codec,
}

// SAFETY: a cpm_decoder is a heap object owned exclusively by this value. libavcodec decoders
// can be used from any thread as long as calls do not overlap, which holds because every
// method that touches the decoder takes `&mut self`, except `current`, which only reads the
// frame description (and returns views tied to `&self`, so no `&mut` call can overlap them).
unsafe impl Send for Decoder {}

impl fmt::Debug for Decoder {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Decoder")
            .field("codec", &self.codec)
            .finish_non_exhaustive()
    }
}

/// Text for a shim or FFmpeg error code.
fn error_text(code: c_int) -> String {
    let mut buf = [0u8; 256];
    // SAFETY: `buf` is writable for `buf.len()` bytes, and cpm_strerror writes at most that
    // many bytes including the terminating NUL.
    unsafe { cpm_strerror(code, buf.as_mut_ptr().cast::<c_char>(), buf.len()) };
    CStr::from_bytes_until_nul(&buf).map_or_else(
        |_| format!("error {code}"),
        |s| s.to_string_lossy().into_owned(),
    )
}

fn decoder_error(context: &'static str, code: c_int) -> MediaError {
    MediaError::Decoder {
        context,
        message: error_text(code),
    }
}

fn progress(code: c_int, context: &'static str) -> Result<Progress, MediaError> {
    match code {
        CPM_OK => Ok(Progress::Done),
        CPM_AGAIN => Ok(Progress::Again),
        CPM_EOF => Ok(Progress::Eof),
        err => Err(decoder_error(context, err)),
    }
}

/// libavcodec version as `(major, minor, micro)`.
pub(crate) fn avcodec_version() -> (u32, u32, u32) {
    // SAFETY: cpm_avcodec_version has no preconditions; it returns a constant.
    let v = unsafe { cpm_avcodec_version() };
    (v >> 16, (v >> 8) & 0xFF, v & 0xFF)
}

impl Decoder {
    /// Opens a decoder. `threads` is the slice thread count (0 lets FFmpeg choose). For audio,
    /// `audio` gives the expected sample rate and channel count, preset on the codec context
    /// (libavcodec's AAC decoder needs the rate for ELD).
    pub(crate) fn new(
        codec: Codec,
        extradata: &[u8],
        threads: u32,
        audio: Option<(u32, u8)>,
    ) -> Result<Self, MediaError> {
        let codec_id = match codec {
            Codec::H264 => CPM_CODEC_H264,
            Codec::Hevc => CPM_CODEC_HEVC,
            Codec::Aac => CPM_CODEC_AAC,
            Codec::Opus => CPM_CODEC_OPUS,
            Codec::Alac => CPM_CODEC_ALAC,
        };
        let threads = i32::try_from(threads.min(64)).unwrap_or(0);
        let (sample_rate, channels) = audio.map_or((0, 0), |(rate, channels)| {
            (i32::try_from(rate).unwrap_or(0), i32::from(channels))
        });
        let mut raw: *mut RawDecoder = ptr::null_mut();
        // SAFETY: `extradata` is a live slice of `extradata.len()` bytes, which the shim
        // copies before returning; `raw` is a valid place for the out pointer.
        let ret = unsafe {
            cpm_decoder_create(
                codec_id,
                extradata.as_ptr(),
                extradata.len(),
                threads,
                sample_rate,
                channels,
                &raw mut raw,
            )
        };
        if ret != CPM_OK {
            return Err(decoder_error("open", ret));
        }
        let raw = NonNull::new(raw).ok_or_else(|| MediaError::Decoder {
            context: "open",
            message: "shim returned no decoder".to_owned(),
        })?;
        Ok(Self { raw, codec })
    }

    /// Feeds one packet. `Again` means frames must be received before it can be accepted.
    pub(crate) fn send(&mut self, packet: &[u8]) -> Result<Progress, MediaError> {
        if packet.is_empty() {
            return Err(MediaError::Decoder {
                context: "send",
                message: "empty packet".to_owned(),
            });
        }
        // SAFETY: `self.raw` is a live decoder (destroyed only in Drop) used exclusively
        // through `&mut self`; the packet slice is valid for `packet.len()` bytes for the
        // duration of the call, and libavcodec copies it.
        let ret = unsafe { cpm_decoder_send(self.raw.as_ptr(), packet.as_ptr(), packet.len()) };
        progress(ret, "send")
    }

    /// Signals end of stream so buffered frames can be received.
    pub(crate) fn send_eof(&mut self) -> Result<Progress, MediaError> {
        // SAFETY: live decoder, exclusive access through `&mut self`.
        let ret = unsafe { cpm_decoder_send_eof(self.raw.as_ptr()) };
        progress(ret, "drain")
    }

    /// Receives the next frame; `Done` makes it available through [`Decoder::current`].
    pub(crate) fn receive(&mut self) -> Result<Progress, MediaError> {
        // SAFETY: live decoder, exclusive access through `&mut self`.
        let ret = unsafe { cpm_decoder_receive(self.raw.as_ptr()) };
        progress(ret, "receive")
    }

    /// Takes the most recently received frame, which must be video, out of the decoder; the
    /// decoder has no current frame afterwards.
    pub(crate) fn take_video(&mut self) -> Result<Option<VideoFrame>, MediaError> {
        let mut raw: *mut RawVideo = ptr::null_mut();
        // SAFETY: live decoder, exclusive access through `&mut self`; `raw` is a valid place
        // for the out pointer.
        let ret = unsafe { cpm_decoder_take_video(self.raw.as_ptr(), &raw mut raw) };
        match ret {
            CPM_OK => Ok(NonNull::new(raw).map(|raw| VideoFrame { raw })),
            CPM_AGAIN => Ok(None),
            err => Err(decoder_error("frame", err)),
        }
    }

    /// Drops all buffered input and output.
    pub(crate) fn flush(&mut self) {
        // SAFETY: live decoder, exclusive access through `&mut self`.
        unsafe { cpm_decoder_flush(self.raw.as_ptr()) };
    }

    /// The most recently received frame, if any.
    pub(crate) fn current(&self) -> Result<Option<Frame<'_>>, MediaError> {
        let mut raw = RawFrame::empty();
        // SAFETY: live decoder; cpm_decoder_current only reads it and writes `raw`, a valid
        // `cpm_frame` (same layout, `#[repr(C)]`).
        let ret = unsafe { cpm_decoder_current(self.raw.as_ptr(), &raw mut raw) };
        match ret {
            CPM_OK => {}
            CPM_AGAIN => return Ok(None),
            err => return Err(decoder_error("frame", err)),
        }
        match raw.kind {
            CPM_KIND_VIDEO => video_view(self, &raw).map(|v| Some(Frame::Video(v))),
            CPM_KIND_AUDIO => audio_view(self, &raw).map(|a| Some(Frame::Audio(a))),
            other => Err(MediaError::Decoder {
                context: "frame",
                message: format!("unknown frame kind {other}"),
            }),
        }
    }
}

impl Drop for Decoder {
    fn drop(&mut self) {
        // SAFETY: the decoder is live and owned by this value; nothing can use it afterwards.
        unsafe { cpm_decoder_destroy(self.raw.as_ptr()) };
    }
}

/// A video frame taken out of its [`Decoder`] ([`Decoder::take_video`]). It holds
/// libavcodec's reference to the picture's buffers, so the picture stays valid and unchanged
/// until this is dropped, whatever the decoder does meanwhile.
pub(crate) struct VideoFrame {
    raw: NonNull<RawVideo>,
}

// SAFETY: a cpm_video is a heap object owned exclusively by this value. It is only read
// (`view`) through `&self` and freed in Drop; libavcodec counts buffer references
// atomically, so it may be freed on another thread than the decoder's, while the decoder runs
// or after it is destroyed.
unsafe impl Send for VideoFrame {}

impl fmt::Debug for VideoFrame {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("VideoFrame").finish_non_exhaustive()
    }
}

impl VideoFrame {
    /// The picture.
    pub(crate) fn view(&self) -> Result<VideoFrameView<'_>, MediaError> {
        let mut raw = RawFrame::empty();
        // SAFETY: the frame is live (freed only in Drop); cpm_video_describe only reads it
        // and writes `raw`, a valid `cpm_frame` (same layout, `#[repr(C)]`).
        let ret = unsafe { cpm_video_describe(self.raw.as_ptr(), &raw mut raw) };
        if ret != CPM_OK {
            return Err(decoder_error("frame", ret));
        }
        video_view(self, &raw)
    }
}

impl Drop for VideoFrame {
    fn drop(&mut self) {
        // SAFETY: the frame is live and owned by this value; nothing can use it afterwards.
        unsafe { cpm_video_free(self.raw.as_ptr()) };
    }
}

fn bad_frame(message: String) -> MediaError {
    MediaError::Decoder {
        context: "frame",
        message,
    }
}

/// Builds a video view. `_owner` (the decoder, or the frame taken out of it) ties the
/// returned slices to its borrow.
fn video_view<'a, T>(_owner: &'a T, raw: &RawFrame) -> Result<VideoFrameView<'a>, MediaError> {
    let (format, plane_count) = match raw.format {
        CPM_PIX_YUV420P => (PixelFormat::Yuv420p, 3),
        CPM_PIX_NV12 => (PixelFormat::Nv12, 2),
        other => return Err(bad_frame(format!("pixel format {other}"))),
    };
    let width = u32::try_from(raw.width)
        .ok()
        .filter(|&w| w > 0)
        .ok_or_else(|| bad_frame(format!("width {}", raw.width)))?;
    let height = u32::try_from(raw.height)
        .ok()
        .filter(|&h| h > 0)
        .ok_or_else(|| bad_frame(format!("height {}", raw.height)))?;
    let mut planes: [&'a [u8]; 3] = [&[]; 3];
    let mut strides = [0usize; 3];
    for plane in 0..plane_count {
        let (row_bytes, rows) = plane_size(format, width, height, plane);
        let stride = usize::try_from(raw.linesize[plane])
            .ok()
            .filter(|&s| s >= row_bytes)
            .ok_or_else(|| bad_frame(format!("plane {plane} stride {}", raw.linesize[plane])))?;
        let ptr = raw.data[plane];
        if ptr.is_null() || rows == 0 {
            return Err(bad_frame(format!("plane {plane} missing")));
        }
        let len = stride * (rows - 1) + row_bytes;
        // SAFETY: the frame belongs to `_owner`, borrowed for 'a. A decoder's frame stays
        // allocated and unmodified until the next receive/flush/take/destroy, which all need
        // `&mut Decoder` and so cannot happen while this borrow lives; a taken frame, until it
        // is dropped, which cannot happen while it is borrowed (libavcodec does not write to a
        // frame it has output). libavcodec allocates each plane with at least `linesize`
        // bytes for every row of the (cropped) picture, so `len` bytes starting at `ptr`
        // (rows - 1 full strides plus the visible part of the last row) are initialized and
        // readable.
        planes[plane] = unsafe { std::slice::from_raw_parts(ptr, len) };
        strides[plane] = stride;
    }
    let color_space = match raw.colorspace {
        CPM_CSP_BT601 => ColorSpace::Bt601,
        CPM_CSP_BT709 => ColorSpace::Bt709,
        _ => ColorSpace::Unspecified,
    };
    Ok(VideoFrameView {
        width,
        height,
        format,
        full_range: raw.full_range != 0,
        color_space,
        planes,
        strides,
    })
}

/// Builds an audio view. `_owner` ties the returned slices to the decoder borrow.
fn audio_view<'a>(_owner: &'a Decoder, raw: &RawFrame) -> Result<AudioFrameView<'a>, MediaError> {
    let format = match raw.format {
        CPM_SAMPLE_S16 => SampleFormat::S16,
        CPM_SAMPLE_S32 => SampleFormat::S32,
        CPM_SAMPLE_F32 => SampleFormat::F32,
        CPM_SAMPLE_F64 => SampleFormat::F64,
        other => return Err(bad_frame(format!("sample format {other}"))),
    };
    let channels = u8::try_from(raw.channels)
        .ok()
        .filter(|c| (1..=8).contains(c))
        .ok_or_else(|| bad_frame(format!("{} channels", raw.channels)))?;
    let sample_rate = u32::try_from(raw.sample_rate)
        .ok()
        .filter(|&r| r > 0)
        .ok_or_else(|| bad_frame(format!("sample rate {}", raw.sample_rate)))?;
    let samples = usize::try_from(raw.nb_samples)
        .map_err(|_| bad_frame(format!("{} samples", raw.nb_samples)))?;
    let planar = raw.planar != 0;
    let (plane_count, plane_len) = if planar {
        (usize::from(channels), samples * format.bytes())
    } else {
        (1, samples * usize::from(channels) * format.bytes())
    };
    let capacity = usize::try_from(raw.linesize[0]).unwrap_or(0);
    if plane_len > capacity {
        return Err(bad_frame(format!(
            "audio plane of {plane_len} bytes in a {capacity}-byte buffer"
        )));
    }
    let mut planes: [&'a [u8]; 8] = [&[]; 8];
    for (plane, slot) in planes.iter_mut().enumerate().take(plane_count) {
        let ptr = raw.data[plane];
        if ptr.is_null() {
            if plane_len == 0 {
                continue;
            }
            return Err(bad_frame(format!("audio plane {plane} missing")));
        }
        // SAFETY: as for video, the frame lives until the next `&mut` call on the decoder
        // borrowed for 'a. FFmpeg gives every audio plane `linesize[0]` bytes, and the shim
        // reports `linesize[0]` for each plane; `plane_len <= linesize[0]` was checked above.
        *slot = unsafe { std::slice::from_raw_parts(ptr, plane_len) };
    }
    Ok(AudioFrameView {
        sample_rate,
        channels,
        samples,
        format,
        planar,
        planes,
    })
}
