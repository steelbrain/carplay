//! Adaptive playout for the app's audio streams, with `carplay_media::playout` deciding.
//!
//! The app decodes with `MediaCodec` and plays through `AudioTrack`, so the packets and the
//! device queue are on the Kotlin side while the decisions are made here, one [`Playout`] per
//! stream the app plays, as on Linux. For each packet the app's audio thread asks twice: before
//! decoding, whether the RTP timestamp is still wanted ([`Playouts::admit`]); once decoded,
//! what to do with the PCM, given how much audio the `AudioTrack` still holds
//! ([`Playouts::packet`]). The answer is queue it, queue some silence first, or drop it.
//!
//! Streams are addressed by a handle from [`Playouts::open`], not the stream ID, so a stream
//! that the phone tears down and sets up again with the same ID never shares state with the
//! old one while that one's thread winds down.
//!
//! Each packet also tells the running receiver's [`PlaybackClock`] which sample is heard, for
//! the phone's `POST /feedback` (as the Linux audio output does).

use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use carplay_airplay::info::stream_type;
use carplay_airplay::playback::{Heard, PlaybackClock};
use carplay_airplay::session::{AudioStreamInfo, StreamId};
use carplay_media::playout::{Packet, Playout, PlayoutAction, PlayoutRange, SILENCE_PEAK};
use tracing::{debug, info};

/// The smallest device period counted as "starved": the `AudioTrack` playback head moves in
/// steps of the mixer's period, so a queue reading this small may in fact be empty.
pub const MIN_DEVICE_PERIOD: Duration = Duration::from_millis(10);

/// The cushion range for a stream ([`PlayoutRange::for_stream`], shared with Linux).
pub fn range(stream: &AudioStreamInfo) -> PlayoutRange {
    PlayoutRange::for_stream(
        &stream.audio_type,
        stream.stream_type == stream_type::MAIN_HIGH_AUDIO,
        stream.latency_ms,
    )
}

/// An action as the app takes it: `-1` drop, `0` queue, or the microseconds of silence to
/// queue before the packet.
pub fn encode(action: PlayoutAction) -> i64 {
    match action {
        PlayoutAction::Drop => -1,
        PlayoutAction::Queue => 0,
        PlayoutAction::QueueAfterSilence(silence) => i64::try_from(silence.as_micros())
            .unwrap_or(i64::MAX)
            .max(1),
    }
}

/// Whether 16-bit little-endian PCM is near-silent (as `playout::is_silent` judges floats).
pub fn is_silent_pcm16(pcm: &[u8]) -> bool {
    let limit = SILENCE_PEAK * 32768.0;
    pcm.as_chunks::<2>()
        .0
        .iter()
        .all(|s| f32::from(i16::from_le_bytes(*s)).abs() < limit)
}

/// How long `bytes` of 16-bit PCM play.
pub fn pcm16_duration(bytes: usize, channels: u32, rate: u32) -> Duration {
    let frame = 2 * u64::from(channels.max(1));
    let frames = u64::try_from(bytes).unwrap_or(u64::MAX) / frame;
    let nanos = u128::from(frames) * 1_000_000_000 / u128::from(rate.max(1));
    Duration::from_nanos(u64::try_from(nanos).unwrap_or(u64::MAX))
}

/// What a stream's playout did, for the log when it closes.
#[derive(Debug, Clone, PartialEq)]
pub struct Summary {
    /// Stream ID.
    pub stream: u64,
    /// CarPlay audio type.
    pub audio_type: String,
    /// Packets placed.
    pub packets: u64,
    /// The cushion it ended at.
    pub cushion: Duration,
    /// Smoothed jitter.
    pub jitter: Duration,
    /// Times the queue ran dry while packets were still coming.
    pub underruns: u64,
    /// Packets dropped because the queue was past the cap (heard as a skip).
    pub dropped: u64,
    /// Near-silent packets dropped to shrink the queue to the cushion (not heard).
    pub trimmed: u64,
    /// Packets discarded undecoded because their time had passed.
    pub late: u64,
    /// Silence queued for packets that never arrived.
    pub concealed: Duration,
    /// The most audio the phone sent ahead of real time.
    pub max_lead: Duration,
}

impl Summary {
    /// Logs it as the Linux receiver does: at info level if the stream had gaps.
    pub fn log(&self) {
        let Self {
            stream,
            audio_type,
            packets,
            cushion,
            jitter,
            underruns,
            dropped,
            trimmed,
            late,
            concealed,
            max_lead,
        } = self;
        if *underruns > 0 || *dropped > 0 || *late > 0 || !concealed.is_zero() {
            info!(
                stream,
                audio_type,
                packets,
                underruns,
                dropped,
                late,
                ?concealed,
                trimmed,
                ?max_lead,
                ?cushion,
                ?jitter,
                "audio stream had gaps (network jitter or loss)"
            );
        } else {
            info!(
                stream,
                audio_type,
                packets,
                trimmed,
                ?max_lead,
                ?cushion,
                ?jitter,
                "audio stream played without gaps"
            );
        }
    }
}

#[derive(Debug)]
struct Entry {
    stream: u64,
    audio_type: String,
    playout: Playout,
    packets: u64,
    clock_rate: u32,
    /// The device period: audio past the playback head still to come out.
    period: Duration,
}

/// The playout state of every stream the app plays.
#[derive(Debug, Default)]
pub struct Playouts {
    next: AtomicU64,
    streams: Mutex<HashMap<u64, Entry>>,
    /// The running receiver's, told what each stream is playing.
    clock: Mutex<Option<Arc<PlaybackClock>>>,
}

impl Playouts {
    /// Where to report what each stream plays from now on (`None`: nowhere, no receiver).
    pub fn set_clock(&self, clock: Option<Arc<PlaybackClock>>) {
        *self.clock.lock().unwrap_or_else(PoisonError::into_inner) = clock;
    }

    fn clock(&self) -> Option<Arc<PlaybackClock>> {
        self.clock
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    fn with<T>(&self, handle: u64, f: impl FnOnce(&mut Entry) -> T) -> Option<T> {
        self.streams
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .get_mut(&handle)
            .map(f)
    }

    /// Starts the playout of a stream at the bottom of `range`; `clock_rate` is the RTP clock
    /// (the stream's sample rate). Returns the handle for the other calls.
    pub fn open(&self, stream: u64, audio_type: &str, range: PlayoutRange, clock_rate: u32) -> u64 {
        let handle = self.next.fetch_add(1, Ordering::Relaxed) + 1;
        let mut playout = Playout::new(range, clock_rate);
        playout.set_starved_below(MIN_DEVICE_PERIOD);
        debug!(stream, audio_type, ?range, clock_rate, "audio playout");
        self.streams
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .insert(
                handle,
                Entry {
                    stream,
                    audio_type: audio_type.to_owned(),
                    playout,
                    packets: 0,
                    clock_rate,
                    period: MIN_DEVICE_PERIOD,
                },
            );
        handle
    }

    /// The app (re)opened the `AudioTrack`: what it holds is gone, and a queue of at most
    /// `period` counts as empty.
    pub fn device(&self, handle: u64, period: Duration) {
        let stream = self.with(handle, |entry| {
            entry.period = period.max(MIN_DEVICE_PERIOD);
            entry.playout.set_starved_below(entry.period);
            entry.playout.reset();
            entry.stream
        });
        if let (Some(stream), Some(clock)) = (stream, self.clock()) {
            clock.clear(StreamId(stream));
        }
    }

    /// Whether a packet with this RTP timestamp is still wanted; `false` for an old or
    /// duplicate one, which the app discards without decoding. Unknown handles admit.
    pub fn admit(&self, handle: u64, timestamp: u32) -> bool {
        self.with(handle, |entry| entry.playout.admit(timestamp))
            .unwrap_or(true)
    }

    /// What to do with a decoded packet: `pcm` is its 16-bit little-endian PCM at `rate`
    /// with `channels`, and `queued` the audio the device holds and has not played yet.
    /// Unknown handles queue.
    #[allow(clippy::too_many_arguments)] // One packet's facts, straight from the JNI call.
    pub fn packet(
        &self,
        handle: u64,
        now: Instant,
        timestamp: u32,
        queued: Duration,
        pcm: &[u8],
        channels: u32,
        rate: u32,
    ) -> PlayoutAction {
        let clock = self.clock();
        self.with(handle, |entry| {
            let before = entry.playout.target();
            let duration = pcm16_duration(pcm.len(), channels, rate);
            let action = entry.playout.on_packet(Packet {
                now,
                timestamp,
                queued,
                duration,
                silent: is_silent_pcm16(pcm),
            });
            entry.packets += 1;
            if let Some(clock) = &clock {
                // The app queues the action's audio now, after what the track holds.
                let added = match action {
                    PlayoutAction::Drop => Duration::ZERO,
                    PlayoutAction::Queue => duration,
                    PlayoutAction::QueueAfterSilence(silence) => silence + duration,
                };
                let stream = StreamId(entry.stream);
                match entry.playout.heard(queued + added, entry.period) {
                    Some(timestamp) => clock.set(
                        stream,
                        Heard {
                            timestamp,
                            at: now,
                            sample_rate: entry.clock_rate,
                        },
                    ),
                    None => clock.clear(stream),
                }
            }
            if entry.playout.target() != before {
                debug!(
                    stream = entry.stream,
                    from = ?before,
                    to = ?entry.playout.target(),
                    jitter = ?entry.playout.jitter(),
                    underruns = entry.playout.underruns(),
                    "audio cushion adjusted to the link"
                );
            }
            action
        })
        .unwrap_or(PlayoutAction::Queue)
    }

    /// Ends a stream's playout and returns what it did.
    pub fn close(&self, handle: u64) -> Option<Summary> {
        let (entry, reopened) = {
            let mut streams = self.streams.lock().unwrap_or_else(PoisonError::into_inner);
            let entry = streams.remove(&handle)?;
            let reopened = streams.values().any(|e| e.stream == entry.stream);
            (entry, reopened)
        };
        // A stream set up again with the same ID reports for itself.
        if !reopened && let Some(clock) = self.clock() {
            clock.clear(StreamId(entry.stream));
        }
        let p = &entry.playout;
        Some(Summary {
            stream: entry.stream,
            audio_type: entry.audio_type,
            packets: entry.packets,
            cushion: p.target(),
            jitter: p.jitter(),
            underruns: p.underruns(),
            dropped: p.dropped(),
            trimmed: p.trimmed(),
            late: p.late(),
            concealed: p.concealed(),
            max_lead: p.max_lead(),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use carplay_airplay::audio_format::{AudioCodec, AudioFormat};

    fn ms(value: u64) -> Duration {
        Duration::from_millis(value)
    }

    fn stream(audio_type: &str, stream_type: i64, latency_ms: Option<u32>) -> AudioStreamInfo {
        AudioStreamInfo {
            id: StreamId(1),
            stream_type,
            audio_type: audio_type.into(),
            format: AudioFormat {
                codec: AudioCodec::AacLc,
                sample_rate: 48_000,
                channels: 2,
                bits_per_sample: 16,
            },
            frames_per_packet: None,
            latency_ms,
            wants_microphone: false,
        }
    }

    /// 20 ms of 48 kHz stereo PCM, a tone loud enough not to count as silence, or silence.
    fn pcm(loud: bool) -> Vec<u8> {
        let sample: i16 = if loud { 8000 } else { 0 };
        (0..960 * 2).flat_map(|_| sample.to_le_bytes()).collect()
    }

    #[test]
    fn ranges_follow_the_audio_type_and_the_phone_latency() {
        // Music plays at the phone's latency, in step with a video's picture on the phone.
        assert_eq!(
            range(&stream("media", 102, Some(1000))),
            PlayoutRange::new(ms(1000), ms(1000))
        );
        assert_eq!(
            range(&stream("telephony", 100, Some(80))),
            PlayoutRange::new(ms(40), ms(80))
        );
        assert_eq!(
            range(&stream("speechRecognition", 100, None)),
            PlayoutRange::new(ms(40), ms(80))
        );
        assert_eq!(
            range(&stream("default", 101, None)),
            PlayoutRange::new(ms(60), ms(250))
        );
        assert_eq!(range(&stream("default", 102, None)).max, ms(1000));
        assert_eq!(
            range(&stream("media", 102, Some(30))),
            PlayoutRange::new(ms(30), ms(30))
        );
    }

    #[test]
    fn actions_encode_for_the_app() {
        assert_eq!(encode(PlayoutAction::Drop), -1);
        assert_eq!(encode(PlayoutAction::Queue), 0);
        assert_eq!(encode(PlayoutAction::QueueAfterSilence(ms(120))), 120_000);
        assert_eq!(
            encode(PlayoutAction::QueueAfterSilence(Duration::from_nanos(10))),
            1
        );
    }

    #[test]
    fn pcm_silence_and_duration() {
        assert!(is_silent_pcm16(&pcm(false)));
        assert!(!is_silent_pcm16(&pcm(true)));
        // About -50 dBFS is the line: 90 is under it, 120 over.
        assert!(is_silent_pcm16(&90i16.to_le_bytes()));
        assert!(!is_silent_pcm16(&(-120i16).to_le_bytes()));
        assert_eq!(pcm16_duration(3840, 2, 48_000), ms(20));
        assert_eq!(pcm16_duration(640, 1, 16_000), ms(20));
        assert_eq!(pcm16_duration(10, 0, 0), Duration::from_secs(5));
    }

    #[test]
    fn a_stream_starts_behind_a_cushion_grows_on_a_late_packet_and_reports() {
        let playouts = Playouts::default();
        let range = PlayoutRange::new(ms(120), ms(750));
        let handle = playouts.open(7, "media", range, 48_000);
        playouts.device(handle, ms(20));
        let start = Instant::now();
        let loud = pcm(true);

        // First packet into an empty track: 120 ms of silence first.
        assert_eq!(
            playouts.packet(handle, start, 0, Duration::ZERO, &loud, 2, 48_000),
            PlayoutAction::QueueAfterSilence(ms(120))
        );
        // On time, with the queue holding the cushion: queued as is.
        assert_eq!(
            playouts.packet(handle, start + ms(20), 960, ms(120), &loud, 2, 48_000),
            PlayoutAction::Queue
        );
        // A duplicate is refused before decoding.
        assert!(!playouts.admit(handle, 0));
        assert!(playouts.admit(handle, 1920));
        // The link stalls for 300 ms: the track ran dry, so the next packet is late and the
        // cushion grows by half (180 ms), queued as silence before it.
        let action = playouts.packet(
            handle,
            start + ms(340),
            1920,
            Duration::ZERO,
            &loud,
            2,
            48_000,
        );
        assert_eq!(action, PlayoutAction::QueueAfterSilence(ms(180)));

        let summary = playouts.close(handle).unwrap();
        assert_eq!(summary.stream, 7);
        assert_eq!(summary.packets, 3);
        assert_eq!(summary.underruns, 1);
        assert_eq!(summary.late, 1);
        assert_eq!(summary.cushion, ms(180));
        assert!(playouts.close(handle).is_none());
    }

    #[test]
    fn handles_keep_reopened_streams_apart_and_unknown_ones_pass() {
        let playouts = Playouts::default();
        let range = PlayoutRange::new(ms(40), ms(80));
        let old = playouts.open(3, "telephony", range, 48_000);
        let new = playouts.open(3, "telephony", range, 48_000);
        assert_ne!(old, new);
        let now = Instant::now();
        let loud = pcm(true);
        playouts.packet(new, now, 0, Duration::ZERO, &loud, 2, 48_000);
        // The old stream closing does not end the new one.
        assert_eq!(playouts.close(old).unwrap().packets, 0);
        assert!(!playouts.admit(new, 0));
        // A handle that is gone admits and queues, so audio never stops for bookkeeping.
        assert!(playouts.admit(old, 0));
        assert_eq!(
            playouts.packet(old, now, 0, Duration::ZERO, &loud, 2, 48_000),
            PlayoutAction::Queue
        );
    }

    #[test]
    fn a_gap_in_the_timestamps_is_filled_with_silence_of_its_length() {
        let playouts = Playouts::default();
        let handle = playouts.open(1, "media", PlayoutRange::new(ms(120), ms(750)), 48_000);
        let start = Instant::now();
        let loud = pcm(true);
        playouts.packet(handle, start, 0, Duration::ZERO, &loud, 2, 48_000);
        // Two 20 ms packets never arrive; the next one comes on time with the queue intact.
        assert_eq!(
            playouts.packet(handle, start + ms(60), 960 * 3, ms(80), &loud, 2, 48_000),
            PlayoutAction::QueueAfterSilence(ms(40))
        );
        let summary = playouts.close(handle).unwrap();
        assert_eq!(summary.concealed, ms(40));
        assert_eq!(summary.underruns, 0);
    }

    #[test]
    fn the_receiver_is_told_what_is_heard() {
        let playouts = Playouts::default();
        let clock = Arc::new(PlaybackClock::default());
        playouts.set_clock(Some(clock.clone()));
        let range = PlayoutRange::new(ms(120), ms(750));
        let handle = playouts.open(7, "media", range, 48_000);
        playouts.device(handle, ms(20));
        let start = Instant::now();
        let loud = pcm(true);
        let packet = |i: u32| {
            let (at, queued) = if i == 0 {
                (start, Duration::ZERO)
            } else {
                (start + ms(20) * i, ms(120))
            };
            playouts.packet(handle, at, 960 * i, queued, &loud, 2, 48_000)
        };
        // The stream starts behind 120 ms of silence, and the track plays 20 ms (the device
        // period) after its head: its first sample is heard at 140 ms.
        assert_eq!(packet(0), PlayoutAction::QueueAfterSilence(ms(120)));
        for i in 1..=6 {
            assert_eq!(packet(i), PlayoutAction::Queue);
            assert_eq!(clock.get(StreamId(7)), None, "silence at {i}");
        }
        // At 200 ms the sample 60 ms in is heard.
        for i in 7..=10 {
            packet(i);
        }
        let heard = Heard {
            timestamp: 2880,
            at: start + ms(200),
            sample_rate: 48_000,
        };
        assert_eq!(clock.get(StreamId(7)), Some(heard));

        // A new track holds nothing of it.
        playouts.device(handle, ms(20));
        assert_eq!(clock.get(StreamId(7)), None);
        // The stream set up again with its ID reports for itself while the old one closes;
        // once it closes too, nothing is heard.
        let again = playouts.open(7, "media", range, 48_000);
        clock.set(StreamId(7), heard);
        playouts.close(handle);
        assert_eq!(clock.get(StreamId(7)), Some(heard));
        playouts.close(again);
        assert_eq!(clock.get(StreamId(7)), None);
    }
}
