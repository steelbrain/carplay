//! Audio playback and microphone capture through SDL.
//!
//! Each [`AudioOutput`] opens its own SDL playback device, so several streams (main audio,
//! alternate audio such as navigation prompts, media) play at once and are mixed by SDL 3
//! (sdl2-compat) or the sound server (PipeWire, PulseAudio, ALSA dmix). Handles are `Send`
//! and can live in tokio tasks; see the crate docs for how SDL's thread rules are kept.
//!
//! An output or microphone opened while SDL's audio is down (it lost a device, the sound
//! server probably went away, and no device opens) waits for it instead of failing: it tries
//! for a device every [`DEVICE_RETRY`] while `ffi::sdl` restarts SDL's audio, further and
//! further apart, until one opens.

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{self, RecvTimeoutError};
use std::sync::{Arc, Mutex, PoisonError, Weak};
use std::time::{Duration, Instant};

use crate::linux::decoder::AudioDecoder;
use crate::linux::ffi::sdl::{CaptureDevice, CaptureSink, PlaybackDevice};
use crate::pcm::{self, Chunker, GainRamp};
use crate::playout::{self, Packet, Playout, PlayoutAction, PlayoutRange};
use crate::{AudioFormat, CaptureChunk, DEFAULT_CUSHION, DEFAULT_MAX_CUSHION, MediaError};

/// Device buffer of about 10 ms (a power of two, as SDL prefers), at least 256 frames.
fn buffer_frames(sample_rate: u32) -> u16 {
    let target = (sample_rate / 100).clamp(256, 4096).next_power_of_two();
    u16::try_from(target).unwrap_or(4096)
}

/// How long one device buffer plays.
fn device_period(sample_rate: u32) -> Duration {
    Duration::from_secs_f64(f64::from(buffer_frames(sample_rate)) / f64::from(sample_rate.max(1)))
}

/// How often an output or microphone waiting for SDL's audio tries for a device again. Each
/// try fails at once until SDL's audio is due for its next restart.
const DEVICE_RETRY: Duration = Duration::from_millis(500);

/// The device of an [`AudioOutput`].
#[derive(Debug)]
enum Playback {
    Open(PlaybackDevice),
    /// None yet: SDL's audio was down when the output opened. One is tried for at `retry_at`.
    Waiting {
        retry_at: Instant,
    },
}

impl Playback {
    fn queue(&mut self, samples: &[f32]) -> Result<(), MediaError> {
        match self {
            Self::Open(device) => device.queue(samples),
            Self::Waiting { .. } => Ok(()),
        }
    }

    fn queued_bytes(&self) -> u32 {
        match self {
            Self::Open(device) => device.queued_bytes(),
            Self::Waiting { .. } => 0,
        }
    }

    fn clear(&self) {
        if let Self::Open(device) = self {
            device.clear();
        }
    }
}

/// A playout state for `format` within `range`, counting a queue under one device buffer
/// as empty.
fn new_playout(format: AudioFormat, range: PlayoutRange, device_rate: u32) -> Playout {
    let mut playout = Playout::new(range, format.sample_rate);
    playout.set_starved_below(device_period(device_rate));
    playout
}

/// Plays one audio stream: decodes packets and queues the samples on an SDL device.
///
/// Volume is applied when samples are queued, so a change takes effect after what is already
/// queued (see [`AudioOutput::queued_duration`]).
///
/// Packets arrive over Wi-Fi with jitter, so playback runs a little behind, by a cushion
/// that adapts to the link within the range set by [`AudioOutput::set_playout`]: see
/// [`Playout`](crate::playout::Playout).
#[derive(Debug)]
pub struct AudioOutput {
    format: AudioFormat,
    decoder: AudioDecoder,
    device: Playback,
    device_rate: u32,
    device_channels: u8,
    gain: Mutex<GainRamp>,
    decoded: Vec<f32>,
    mixed: Vec<f32>,
    playout: Playout,
}

impl AudioOutput {
    /// Opens the default playback device for `format`. The device takes 32-bit float samples
    /// at the decoder's output rate (48 kHz for Opus) with the stream's channel count; SDL or
    /// the sound server converts to what the hardware wants.
    ///
    /// While SDL's audio is down (SDL lost a device, the sound server probably went away, and
    /// no device opens), the output opens without a device and waits: [`AudioOutput::push`]
    /// drops packets and tries for a device every half second, and the output plays from the
    /// first packet after one opens.
    pub fn open(format: AudioFormat) -> Result<Self, MediaError> {
        let decoder = AudioDecoder::new(format)?;
        let device_rate = format.output_sample_rate();
        let device_channels = format.channels;
        let device =
            match PlaybackDevice::open(device_rate, device_channels, buffer_frames(device_rate)) {
                Ok(device) => Playback::Open(device),
                Err(err) if err.outage => {
                    tracing::debug!(error = %err.error, "audio output waits for SDL's audio");
                    Playback::Waiting {
                        retry_at: Instant::now() + DEVICE_RETRY,
                    }
                }
                Err(err) => return Err(err.error),
            };
        Ok(Self {
            format,
            decoder,
            device,
            device_rate,
            device_channels,
            gain: Mutex::new(GainRamp::default()),
            decoded: Vec::new(),
            mixed: Vec::new(),
            playout: new_playout(
                format,
                PlayoutRange::new(DEFAULT_CUSHION, DEFAULT_MAX_CUSHION),
                device_rate,
            ),
        })
    }

    /// Sets the range the jitter cushion moves in: the smallest on a clean link, the largest
    /// on the worst (keep it within the latency the phone allows). Resets the cushion to the
    /// bottom of the range.
    pub fn set_playout(&mut self, range: PlayoutRange) {
        self.playout = new_playout(self.format, range, self.device_rate);
    }

    /// The cushion the stream is aiming for now.
    pub fn cushion(&self) -> Duration {
        self.playout.target()
    }

    /// Smoothed packet jitter (RFC 3550).
    pub fn jitter(&self) -> Duration {
        self.playout.jitter()
    }

    /// Times the queue ran dry while packets were still arriving (each is an audible gap).
    pub fn underruns(&self) -> u64 {
        self.playout.underruns()
    }

    /// Packets dropped because the queue was past the hard cap (heard as a skip).
    pub fn dropped_packets(&self) -> u64 {
        self.playout.dropped()
    }

    /// Near-silent packets dropped to shrink the queue to the cushion (not heard).
    pub fn trimmed_packets(&self) -> u64 {
        self.playout.trimmed()
    }

    /// The most audio the phone sent ahead of real time (see [`playout::Playout::max_lead`]).
    pub fn max_lead(&self) -> Duration {
        self.playout.max_lead()
    }

    /// The RTP timestamp at the output now: the end of the queue, less what is queued and the
    /// device's buffer after it. `None` until the first packet is heard.
    pub fn heard(&self) -> Option<u32> {
        self.playout
            .heard(self.queued_duration(), device_period(self.device_rate))
    }

    /// Packets discarded undecoded because their timestamp had already passed (reordered or
    /// duplicated).
    pub fn late_packets(&self) -> u64 {
        self.playout.late()
    }

    /// Silence queued in place of packets that never arrived.
    pub fn concealed(&self) -> Duration {
        self.playout.concealed()
    }

    /// The stream format this output was opened with.
    pub fn format(&self) -> AudioFormat {
        self.format
    }

    /// Decodes one compressed packet (or a chunk of PCM bytes) carrying RTP `timestamp` and
    /// queues the result, as the adaptive playout decides: after silence that fills a gap in
    /// the timestamps or refills the cushion, or not at all when the packet is older than the
    /// stream position (not even decoded) or far too much is queued.
    ///
    /// A decode error only affects this packet (its time is filled with silence when the
    /// next one comes); keep pushing the next ones. If the decoder reports a different output
    /// rate than expected (for example AAC with implicit SBR), the device is reopened at that
    /// rate, dropping what was queued. [`MediaError::AudioClosed`] means the device is gone
    /// for good (SDL shut down, or lost it): open a new output. An output waiting for SDL's
    /// audio (see [`AudioOutput::open`]) drops the packet unless a device opens for it now.
    pub fn push(&mut self, data: &[u8], timestamp: u32) -> Result<(), MediaError> {
        if !self.has_device()? {
            return Ok(());
        }
        if !self.playout.admit(timestamp) {
            return Ok(());
        }
        self.decoded.clear();
        let info = self.decoder.decode(data, &mut self.decoded)?;
        if self.decoded.is_empty() {
            return Ok(());
        }
        if info.sample_rate != self.device_rate {
            tracing::warn!(
                expected = self.device_rate,
                decoded = info.sample_rate,
                "decoded audio rate differs from the device; reopening"
            );
            self.device = Playback::Open(
                PlaybackDevice::open(
                    info.sample_rate,
                    self.device_channels,
                    buffer_frames(info.sample_rate),
                )
                .map_err(|err| err.error)?,
            );
            self.device_rate = info.sample_rate;
            self.playout
                .set_starved_below(device_period(info.sample_rate));
            self.playout.reset();
        }
        let frames = self.decoded.len() / usize::from(info.channels.max(1));
        let frames = u32::try_from(frames).unwrap_or(u32::MAX);
        let duration =
            Duration::from_secs_f64(f64::from(frames) / f64::from(info.sample_rate.max(1)));
        let before = self.playout.target();
        let action = self.playout.on_packet(Packet {
            now: Instant::now(),
            timestamp,
            queued: self.queued_duration(),
            duration,
            silent: playout::is_silent(&self.decoded),
        });
        if self.playout.target() != before {
            tracing::debug!(
                from = ?before,
                to = ?self.playout.target(),
                jitter = ?self.playout.jitter(),
                underruns = self.playout.underruns(),
                "audio cushion adjusted to the link"
            );
        }
        match action {
            PlayoutAction::Drop => return Ok(()),
            PlayoutAction::QueueAfterSilence(silence) => self.queue_silence(silence)?,
            PlayoutAction::Queue => {}
        }
        self.mixed.clear();
        {
            let mut gain = self.gain.lock().unwrap_or_else(PoisonError::into_inner);
            pcm::remix(
                &self.decoded,
                info.channels,
                self.device_channels,
                &mut gain,
                &mut self.mixed,
            );
        }
        self.device.queue(&self.mixed)
    }

    /// Whether the output has a device; one waiting for SDL's audio tries for one when its
    /// wait is over. A device that does not open for another reason than SDL's audio being
    /// down ends the wait with [`MediaError::AudioClosed`], so the caller opens the output
    /// again and learns why.
    fn has_device(&mut self) -> Result<bool, MediaError> {
        let Playback::Waiting { retry_at } = &mut self.device else {
            return Ok(true);
        };
        let now = Instant::now();
        if now < *retry_at {
            return Ok(false);
        }
        *retry_at = now + DEVICE_RETRY;
        match PlaybackDevice::open(
            self.device_rate,
            self.device_channels,
            buffer_frames(self.device_rate),
        ) {
            Ok(device) => {
                tracing::info!(format = ?self.format, "audio output has a device again");
                self.device = Playback::Open(device);
                self.playout.reset();
                Ok(true)
            }
            Err(err) if err.outage => Ok(false),
            Err(err) => {
                tracing::debug!(error = %err.error, "audio output stops waiting for a device");
                Err(MediaError::AudioClosed)
            }
        }
    }

    /// Sets the linear gain (1.0 = unchanged, 0.0 = silent) immediately, cancelling a ramp.
    /// Values above 1.0 amplify and may clip; negative values count as 0.
    pub fn set_volume(&self, volume: f32) {
        self.gain
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .set(volume);
    }

    /// Moves the gain linearly from its current value to `volume` over `duration` of
    /// audio, e.g. for ducking: `ramp_volume(db_to_gain(-12.0), Duration::from_millis(500))`.
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    pub fn ramp_volume(&self, volume: f32, duration: Duration) {
        // Saturating float to int; durations are seconds, far from overflow.
        let frames = (duration.as_secs_f64() * f64::from(self.device_rate)).round() as u64;
        self.gain
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .ramp_to(volume, frames);
    }

    /// The gain the output is at or ramping towards.
    pub fn volume(&self) -> f32 {
        self.gain
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .target()
    }

    /// Drops queued audio and decoder state (for a stream flush or seek). The next packet
    /// starts behind a fresh cushion.
    pub fn flush(&mut self) {
        self.device.clear();
        self.decoder.reset();
        self.playout.reset();
    }

    #[expect(
        clippy::cast_possible_truncation,
        clippy::cast_sign_loss,
        reason = "at most one second of frames, far below usize::MAX"
    )]
    fn queue_silence(&mut self, duration: Duration) -> Result<(), MediaError> {
        let frames = (duration.as_secs_f64() * f64::from(self.device_rate)).round() as usize;
        self.mixed.clear();
        self.mixed
            .resize(frames * usize::from(self.device_channels), 0.0);
        self.device.queue(&self.mixed)
    }

    /// How much audio is queued and not yet played. Zero once the device is closed (SDL shut
    /// down, or lost it), and while the output waits for a device.
    pub fn queued_duration(&self) -> Duration {
        let bytes_per_second = u64::from(self.device_rate)
            * u64::from(self.device_channels)
            * PlaybackDevice::BYTES_PER_SAMPLE;
        if bytes_per_second == 0 {
            return Duration::ZERO;
        }
        let bytes = u64::from(self.device.queued_bytes());
        Duration::from_micros(bytes * 1_000_000 / bytes_per_second)
    }
}

/// Chunks buffered between the capture callback and the receiver before chunks are dropped.
const CAPTURE_CHANNEL_CHUNKS: usize = 50;

/// Microphone capture. Chunks of interleaved 16-bit samples arrive on the channel returned
/// by [`AudioInput::open`], each saying how many were dropped before it. Capture stops, and
/// the channel closes, when the handle is dropped, when SDL shuts down (`run_ui` returned),
/// or when SDL loses the device (unplugged, or the sound server went away); after that, open
/// the microphone again to go on capturing.
#[derive(Debug)]
pub struct AudioInput {
    /// Held for its Drop, which stops capture. `None` while the microphone waits for SDL's
    /// audio (see [`AudioInput::open`]); the waiting thread puts the device here.
    _device: Arc<Mutex<Option<CaptureDevice>>>,
    /// Held while a thread waits for a device; dropping it ends that thread's wait.
    _waiting: Option<mpsc::Sender<()>>,
    dropped: Arc<AtomicU64>,
    sample_rate: u32,
    channels: u8,
    frames_per_chunk: u32,
}

impl AudioInput {
    /// Opens the default capture device at `sample_rate` with `channels` (SDL converts from
    /// the hardware format). Each chunk holds `frames_per_chunk * channels` samples, e.g.
    /// `open(16_000, 1, 320)` gives 20 ms mono chunks. If the receiver falls more than 50
    /// chunks behind, new chunks are dropped (see [`AudioInput::dropped_chunks`]).
    ///
    /// While SDL's audio is down (SDL lost a device, the sound server probably went away, and
    /// no device opens), the microphone opens without a device and waits: a thread tries for
    /// one every half second, and chunks come once it opens. If the device does not open for
    /// another reason, the channel closes.
    pub fn open(
        sample_rate: u32,
        channels: u8,
        frames_per_chunk: u32,
    ) -> Result<(Self, tokio::sync::mpsc::Receiver<CaptureChunk>), MediaError> {
        if !(8_000..=192_000).contains(&sample_rate) {
            return Err(MediaError::InvalidAudioFormat(format!(
                "capture rate {sample_rate} Hz outside 8000..=192000"
            )));
        }
        if !(1..=8).contains(&channels) {
            return Err(MediaError::InvalidAudioFormat(format!(
                "{channels} capture channels (expected 1..=8)"
            )));
        }
        if frames_per_chunk == 0 || frames_per_chunk > sample_rate {
            return Err(MediaError::InvalidAudioFormat(format!(
                "{frames_per_chunk} frames per chunk (expected 1 up to one second)"
            )));
        }
        let chunk_samples = usize::try_from(frames_per_chunk)
            .map_err(|_| MediaError::InvalidAudioFormat("chunk too large".to_owned()))?
            * usize::from(channels);
        let (tx, rx) = tokio::sync::mpsc::channel(CAPTURE_CHANNEL_CHUNKS);
        let dropped = Arc::new(AtomicU64::new(0));
        let dropped_in_callback = Arc::clone(&dropped);
        let mut chunker = Chunker::new(chunk_samples);
        let mut dropped_since_sent = 0u32;
        let sink = Box::new(move |bytes: &[u8]| {
            chunker.push(bytes, |samples| {
                let chunk = CaptureChunk {
                    samples,
                    dropped_before: dropped_since_sent,
                };
                if tx.try_send(chunk).is_ok() {
                    dropped_since_sent = 0;
                } else {
                    dropped_since_sent = dropped_since_sent.saturating_add(1);
                    dropped_in_callback.fetch_add(1, Ordering::Relaxed);
                }
            });
        });
        let (device, waiting) =
            match CaptureDevice::open(sample_rate, channels, buffer_frames(sample_rate), sink) {
                Ok(device) => (Arc::new(Mutex::new(Some(device))), None),
                Err((err, Some(sink))) if err.outage => {
                    tracing::debug!(error = %err.error, "microphone waits for SDL's audio");
                    let device = Arc::new(Mutex::new(None));
                    let waiting =
                        wait_for_capture(Arc::downgrade(&device), sample_rate, channels, sink)?;
                    (device, Some(waiting))
                }
                Err((err, _)) => return Err(err.error),
            };
        Ok((
            Self {
                _device: device,
                _waiting: waiting,
                dropped,
                sample_rate,
                channels,
                frames_per_chunk,
            },
            rx,
        ))
    }

    /// Capture rate in Hz.
    pub fn sample_rate(&self) -> u32 {
        self.sample_rate
    }

    /// Interleaved channels per chunk.
    pub fn channels(&self) -> u8 {
        self.channels
    }

    /// Sample frames per chunk.
    pub fn frames_per_chunk(&self) -> u32 {
        self.frames_per_chunk
    }

    /// Chunks dropped because the receiver was full or closed.
    pub fn dropped_chunks(&self) -> u64 {
        self.dropped.load(Ordering::Relaxed)
    }
}

/// Starts the thread a microphone waiting for SDL's audio has: every [`DEVICE_RETRY`] it tries
/// to open the capture device, and puts it in `slot` once it opens. It stops then, when the
/// returned sender is dropped (the [`AudioInput`] went), or when the device does not open for
/// another reason than SDL's audio being down: it drops `sink` then, which closes the chunk
/// channel, so the caller opens the microphone again and learns why.
fn wait_for_capture(
    slot: Weak<Mutex<Option<CaptureDevice>>>,
    sample_rate: u32,
    channels: u8,
    sink: CaptureSink,
) -> Result<mpsc::Sender<()>, MediaError> {
    let (waiting, gone) = mpsc::channel::<()>();
    let wait = move || {
        let mut sink = sink;
        // Nothing is sent: the sender going away ends the wait.
        while let Err(RecvTimeoutError::Timeout) = gone.recv_timeout(DEVICE_RETRY) {
            match CaptureDevice::open(sample_rate, channels, buffer_frames(sample_rate), sink) {
                Ok(device) => {
                    tracing::info!("microphone has a device again");
                    // If the AudioInput went meanwhile, the device closes here.
                    if let Some(slot) = slot.upgrade() {
                        *slot.lock().unwrap_or_else(PoisonError::into_inner) = Some(device);
                    }
                    return;
                }
                Err((err, Some(back))) if err.outage => sink = back,
                Err((err, _)) => {
                    tracing::warn!(error = %err.error, "microphone did not open; its channel closes");
                    return;
                }
            }
        }
    };
    std::thread::Builder::new()
        .name("carplay-mic-wait".to_owned())
        .spawn(wait)
        .map_err(|e| MediaError::Thread(format!("spawn microphone wait: {e}")))?;
    Ok(waiting)
}

#[cfg(test)]
mod tests {
    use super::buffer_frames;

    #[test]
    fn buffer_sizes() {
        assert_eq!(buffer_frames(48_000), 512);
        assert_eq!(buffer_frames(44_100), 512);
        assert_eq!(buffer_frames(16_000), 256);
        assert_eq!(buffer_frames(192_000), 2048);
    }
}
