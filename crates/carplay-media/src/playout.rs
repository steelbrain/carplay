//! Adaptive playout: how far behind the network a stream plays, adjusted to the link.
//!
//! Over Wi-Fi, audio packets arrive with jitter (power-save wake-ups, retries, other
//! traffic), and some never arrive. Playing them as they come leaves gaps whenever one is
//! late, so a stream plays a little behind, with that much audio queued: the cushion. A
//! clean link needs only a small cushion, and a bad one needs more. [`Playout`] places each
//! packet by its RTP timestamp and moves the cushion within the range the stream allows.
//!
//! Placing packets:
//!
//! - **Contiguous** packets (the timestamp the previous one ended at) are queued.
//! - **A gap in the timestamps** (lost packets, or a phone that sends nothing during silence,
//!   as Opus DTX does) is filled with exactly that much silence, so the audio after it plays
//!   when it should and the cushion is kept. If the queue ran dry while waiting, the
//!   silence the device already played counts towards the gap.
//! - **A late packet** (its turn passed while the queue was empty) is an underrun, an
//!   audible gap: the cushion grows by half or by 40 ms, whichever is more, and that much
//!   silence goes in before the packet.
//! - **An old packet** (a timestamp before the expected one: reordered or duplicated) is
//!   dropped, before decoding if the caller asks [`Playout::admit`] first.
//! - **A pause** (a late packet after 500 ms without packets, or a timestamp jump of over a
//!   second either way) starts the stream afresh behind a full cushion; it is not an
//!   underrun and gives no jitter sample.
//!
//! Moving the cushion:
//!
//! - **Up, at once,** on an underrun (above).
//! - **Up, quietly,** when the measured jitter calls for more than the cushion holds: extra
//!   silence goes in only before a near-silent packet, where nobody hears it.
//! - **Down, slowly,** after 20 s with no underrun and low jitter: a fifth less each time,
//!   never below what the jitter calls for. The queue follows by dropping near-silent
//!   packets.
//! - **Hard cap:** a queue more than a third past the range's maximum (at least two packets
//!   past it) drops packets whatever they hold. The cap is fixed by the range, not by the
//!   moving cushion, so shrinking the cushion never cuts into the stream; it bounds the
//!   latency after a burst or with a phone clock that runs fast (music: 1 s + 333 ms;
//!   calls: 80 ms + 40 ms).
//!
//! Music is the exception to adapting: it plays at the latency the phone asks for (1 s), a
//! range with no room to move, because the phone delays a video's picture by that much
//! ([`PlayoutRange::for_stream`]).
//!
//! Jitter is the RFC 3550 estimator (section 6.4.1): the difference in transit time of
//! consecutive packets, `D = (Rj - Ri) - (Sj - Si)` from arrival times `R` and RTP
//! timestamps `S`, smoothed as `J += (|D| - J) / 16`. Gaps in the timestamps therefore
//! do not count as jitter. The cushion aims at four times it plus one packet.
//!
//! The phone chooses the codec and bit rate, so the receiver's
//! only lever on a bad link is this buffer. The type is pure logic over the queue length the
//! platform reports, so every platform can use it:
//!
//! ```text
//! let mut playout = Playout::new(range, clock_rate);   // RTP clock: the stream's sample rate
//! playout.set_starved_below(device_period);            // queue reading that counts as empty
//! for each packet (rtp_timestamp, payload):
//!     if !playout.admit(rtp_timestamp) { continue }    // old or duplicate: do not decode
//!     decode it -> samples, their duration
//!     match playout.on_packet(Packet { now, timestamp: rtp_timestamp, queued, duration,
//!                                      silent: is_silent(&samples) }) {
//!         Queue => queue the samples,
//!         QueueAfterSilence(d) => queue d of silence, then the samples,
//!         Drop => discard them,
//!     }
//! after a flush or a device reopen: playout.reset()
//! ```

use std::time::{Duration, Instant};

/// A late packet after this long without packets means the phone had stopped sending (a
/// pause), not that the link failed.
const PAUSE: Duration = Duration::from_millis(500);
/// Timestamp gaps up to this long are filled with silence; a longer jump either way starts
/// the stream afresh.
const MAX_FILL: Duration = Duration::from_secs(1);
/// How long the link must stay clean before the cushion shrinks a step.
const STABLE_FOR: Duration = Duration::from_secs(20);
/// Peak level below which a packet counts as near-silent (about -50 dBFS).
pub const SILENCE_PEAK: f32 = 0.003;

/// The latency music plays at when SETUP gives none: what iPhones ask for on stream 102.
pub const MUSIC_LATENCY: Duration = Duration::from_millis(1000);

/// The cushion range a stream allows.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PlayoutRange {
    /// Smallest cushion, used on a clean link.
    pub min: Duration,
    /// Largest cushion, used on the worst link (within what the phone allows in SETUP).
    pub max: Duration,
}

impl PlayoutRange {
    /// A range from `min` to `max`, with `max` raised to `min` if it is below it and both
    /// capped at one second.
    pub fn new(min: Duration, max: Duration) -> Self {
        let cap = Duration::from_secs(1);
        let min = min.min(cap);
        Self {
            min,
            max: max.max(min).min(cap),
        }
    }

    /// The range for a CarPlay audio stream, on Linux and Android alike.
    ///
    /// Music (stream type 102 or audio type `media`) plays at the latency the phone asks
    /// for in SETUP, 1000 ms: the phone delays the picture of a video on its own screen by
    /// that much. Playing music any earlier put the sound up to a second ahead of the
    /// picture (seen with Instagram on iOS 27). The cost is that a pause is heard up to that
    /// late, which is the phone's own budget.
    ///
    /// Other streams adapt to the link inside their range: small on a clean link, up to the
    /// maximum on a bad one. Calls and Siri get the least, since delay holds up the
    /// conversation. They never get more than the latency the phone allows (80 ms for
    /// voice).
    ///
    /// `audio_type` is SETUP's `audioType`; `main_high` says the stream is the main
    /// high-quality one (stream type 102), which is music whatever its audio type;
    /// `latency_ms` is the latency the phone allows, if it says.
    pub fn for_stream(audio_type: &str, main_high: bool, latency_ms: Option<u32>) -> Self {
        let ms = Duration::from_millis;
        if audio_type == "media"
            || (main_high && !matches!(audio_type, "telephony" | "speechRecognition"))
        {
            let latency = match latency_ms {
                Some(allowed) if allowed > 0 => ms(u64::from(allowed)),
                _ => MUSIC_LATENCY,
            };
            return Self::new(latency, latency);
        }
        let (min, max) = match audio_type {
            "telephony" | "speechRecognition" => (ms(40), ms(80)),
            _ => (
                crate::audio_format::DEFAULT_CUSHION,
                crate::audio_format::DEFAULT_MAX_CUSHION,
            ),
        };
        match latency_ms {
            Some(allowed) if allowed > 0 => {
                let allowed = ms(u64::from(allowed));
                Self::new(min.min(allowed), max.min(allowed))
            }
            _ => Self::new(min, max),
        }
    }

    /// The queue length past which packets are dropped whatever they hold: the maximum plus
    /// a third of it, and at least two packets of `packet` length.
    pub fn hard_cap(&self, packet: Duration) -> Duration {
        self.max + (self.max / 3).max(packet * 2)
    }
}

/// What to do with a decoded packet.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PlayoutAction {
    /// Queue it.
    Queue,
    /// Queue this much silence, then the packet.
    QueueAfterSilence(Duration),
    /// Drop it.
    Drop,
}

/// A decoded packet, as [`Playout::on_packet`] sees it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Packet {
    /// When it arrived.
    pub now: Instant,
    /// Its RTP timestamp, in ticks of the stream's clock (see [`Playout::new`]).
    pub timestamp: u32,
    /// Audio queued on the device and not yet played, before this packet.
    pub queued: Duration,
    /// Audio the packet carries.
    pub duration: Duration,
    /// Whether it is near-silent (see [`is_silent`]).
    pub silent: bool,
}

/// Where the stream stood after the last packet placed.
#[derive(Debug, Clone, Copy)]
struct Last {
    arrival: Instant,
    timestamp: u32,
    /// The timestamp the next packet carries if none is lost.
    expected: u32,
    /// When the queue runs dry unless more is queued.
    end: Instant,
}

/// The adaptive playout state of one stream. See the module documentation.
#[derive(Debug, Clone)]
pub struct Playout {
    range: PlayoutRange,
    clock_rate: u32,
    starved_below: Duration,
    target: Duration,
    /// Smoothed jitter in seconds.
    jitter: f64,
    last: Option<Last>,
    stable_since: Option<Instant>,
    underruns: u64,
    dropped: u64,
    trimmed: u64,
    late: u64,
    concealed: Duration,
    /// The first packet since the stream (re)started: arrival and timestamp.
    anchor: Option<(Instant, u32)>,
    /// How far the timestamps got ahead of the arrival times since `anchor`.
    max_lead: Duration,
    /// The RTP timestamp at the end of the queued audio (after the last queued packet).
    queue_end: Option<u32>,
}

impl Playout {
    /// Starts at the bottom of `range`. `clock_rate` is the RTP clock in ticks per second:
    /// the stream's sample rate (Opus timestamps count at the stream's own rate too).
    pub fn new(range: PlayoutRange, clock_rate: u32) -> Self {
        Self {
            range,
            clock_rate: clock_rate.max(1),
            starved_below: Duration::ZERO,
            target: range.min,
            jitter: 0.0,
            last: None,
            stable_since: None,
            underruns: 0,
            dropped: 0,
            trimmed: 0,
            late: 0,
            concealed: Duration::ZERO,
            anchor: None,
            max_lead: Duration::ZERO,
            queue_end: None,
        }
    }

    /// Counts a queue of at most `threshold` as empty. Use the device period: an audio
    /// backend may report a few frames queued while it is in fact starved (resampler
    /// lookahead). Zero (the default) counts only an empty queue.
    pub fn set_starved_below(&mut self, threshold: Duration) {
        self.starved_below = threshold;
    }

    /// The cushion the stream is aiming for now.
    pub fn target(&self) -> Duration {
        self.target
    }

    /// The range the cushion moves in.
    pub fn range(&self) -> PlayoutRange {
        self.range
    }

    /// Smoothed packet jitter (RFC 3550).
    pub fn jitter(&self) -> Duration {
        Duration::from_secs_f64(self.jitter)
    }

    /// Times a packet arrived after the queue ran dry while packets were still coming (each
    /// is an audible gap).
    pub fn underruns(&self) -> u64 {
        self.underruns
    }

    /// Packets dropped because the queue was past the hard cap: heard as a skip.
    pub fn dropped(&self) -> u64 {
        self.dropped
    }

    /// Near-silent packets dropped to bring the queue back down to the cushion: not heard.
    pub fn trimmed(&self) -> u64 {
        self.trimmed
    }

    /// Packets dropped because their timestamp was already past (reordered or duplicated).
    pub fn late(&self) -> u64 {
        self.late
    }

    /// Silence queued in place of audio that never arrived (gaps in the timestamps).
    pub fn concealed(&self) -> Duration {
        self.concealed
    }

    /// The most audio the phone had sent ahead of real time, measured from the first packet
    /// after each (re)start: a phone that sends faster than it plays (a burst) shows here.
    pub fn max_lead(&self) -> Duration {
        self.max_lead
    }

    /// Forgets the queue (after a flush or a device reopen): the next packet starts behind a
    /// fresh cushion. The learned cushion and jitter are kept.
    pub fn reset(&mut self) {
        self.last = None;
        self.queue_end = None;
    }

    /// The RTP timestamp being heard, given `queued` (the audio queued on the device now)
    /// and `behind` (what plays out after the queue: the device's own buffer). `None` before
    /// the first packet is heard, while the silence the stream started behind still plays.
    pub fn heard(&self, queued: Duration, behind: Duration) -> Option<u32> {
        let end = self.queue_end?;
        let (_, first) = self.anchor?;
        let heard = end.wrapping_sub(self.step(queued + behind));
        (offset(heard, first) >= 0).then_some(heard)
    }

    /// Whether a packet with this timestamp is still wanted. `false` for one older than the
    /// stream position (reordered or a duplicate), which is counted in [`Playout::late`]
    /// and should be discarded without decoding it.
    pub fn admit(&mut self, timestamp: u32) -> bool {
        if self.is_old(timestamp) {
            self.late += 1;
            false
        } else {
            true
        }
    }

    /// Decides what to do with a decoded packet. See the module documentation.
    pub fn on_packet(&mut self, packet: Packet) -> PlayoutAction {
        let Some(last) = self.last else {
            return self.start(&packet);
        };
        if self.is_old(packet.timestamp) {
            self.late += 1;
            return PlayoutAction::Drop;
        }
        let ahead = offset(packet.timestamp, last.expected);
        let jump = self.ticks(ahead.unsigned_abs());
        if jump > MAX_FILL {
            return self.start(&packet);
        }
        let gap = if ahead > self.tolerance() {
            jump
        } else {
            Duration::ZERO
        };
        let since = packet.now.saturating_duration_since(last.arrival);
        let dry_for = if packet.queued <= self.starved_below {
            packet.now.saturating_duration_since(last.end)
        } else {
            Duration::ZERO
        };
        let late = dry_for > gap;
        if late && since >= PAUSE {
            return self.start(&packet);
        }

        let carried =
            f64::from(offset(packet.timestamp, last.timestamp)) / f64::from(self.clock_rate);
        let deviation = (since.as_secs_f64() - carried).abs();
        self.jitter += (deviation - self.jitter) / 16.0;
        let wanted = self.wanted(packet.duration);

        if late {
            self.underruns += 1;
            let grown = (self.target + self.target / 2).max(self.target + ms(40));
            self.target = grown.max(wanted).min(self.range.max);
            self.stable_since = Some(packet.now);
            return self.place(&packet, PlayoutAction::QueueAfterSilence(self.target));
        }

        let fill = gap.saturating_sub(dry_for);
        self.adapt(packet.now, wanted);
        let ahead_of_packet = packet.queued + fill;
        let action = if ahead_of_packet > self.range.hard_cap(packet.duration) {
            self.dropped += 1;
            PlayoutAction::Drop
        } else if packet.silent {
            let slack = packet.duration.max(ms(20));
            if ahead_of_packet > self.target + slack {
                self.trimmed += 1;
                PlayoutAction::Drop
            } else if ahead_of_packet + slack < self.target {
                PlayoutAction::QueueAfterSilence(self.target.saturating_sub(packet.queued))
            } else {
                silence_then(fill)
            }
        } else {
            silence_then(fill)
        };
        if action != PlayoutAction::Drop {
            self.concealed += fill;
        }
        self.place(&packet, action)
    }

    /// Starts the stream afresh at `packet`: behind a full cushion if the queue is empty.
    fn start(&mut self, packet: &Packet) -> PlayoutAction {
        self.stable_since = Some(packet.now);
        self.anchor = Some((packet.now, packet.timestamp));
        let action = if packet.queued <= self.starved_below {
            self.target = self.target.max(self.wanted(packet.duration));
            PlayoutAction::QueueAfterSilence(self.target)
        } else if packet.queued > self.range.hard_cap(packet.duration) {
            self.dropped += 1;
            PlayoutAction::Drop
        } else {
            PlayoutAction::Queue
        };
        self.place(packet, action)
    }

    /// Records where the stream stands after `action` and returns it.
    fn place(&mut self, packet: &Packet, action: PlayoutAction) -> PlayoutAction {
        if let Some((at, timestamp)) = self.anchor {
            let carried = offset(packet.timestamp, timestamp);
            if carried > 0 {
                let carried = self.ticks(carried.unsigned_abs());
                let lead = carried.saturating_sub(packet.now.saturating_duration_since(at));
                self.max_lead = self.max_lead.max(lead);
            }
        }
        let added = match action {
            PlayoutAction::Queue => packet.duration,
            PlayoutAction::QueueAfterSilence(silence) => silence + packet.duration,
            PlayoutAction::Drop => Duration::ZERO,
        };
        if action != PlayoutAction::Drop {
            self.queue_end = Some(packet.timestamp.wrapping_add(self.step(packet.duration)));
        }
        self.last = Some(Last {
            arrival: packet.now,
            timestamp: packet.timestamp,
            expected: packet.timestamp.wrapping_add(self.step(packet.duration)),
            end: packet.now + packet.queued + added,
        });
        action
    }

    /// Follows the jitter up at once, and down a step after a clean stretch.
    fn adapt(&mut self, now: Instant, wanted: Duration) {
        if wanted > self.target {
            self.target = wanted;
            self.stable_since = Some(now);
        } else {
            let stable_since = *self.stable_since.get_or_insert(now);
            if now.saturating_duration_since(stable_since) >= STABLE_FOR {
                self.target = (self.target * 4 / 5).max(wanted);
                self.stable_since = Some(now);
            }
        }
    }

    /// Whether `timestamp` is before the stream position, by less than a resync jump.
    fn is_old(&self, timestamp: u32) -> bool {
        self.last.is_some_and(|last| {
            let ahead = offset(timestamp, last.expected);
            ahead < -self.tolerance() && self.ticks(ahead.unsigned_abs()) <= MAX_FILL
        })
    }

    /// Timestamp slack treated as contiguous (1 ms), for packets whose decoded length is a
    /// frame off their timestamp step.
    fn tolerance(&self) -> i32 {
        i32::try_from(self.clock_rate / 1000)
            .unwrap_or(i32::MAX)
            .max(1)
    }

    fn ticks(&self, ticks: u32) -> Duration {
        Duration::from_secs_f64(f64::from(ticks) / f64::from(self.clock_rate))
    }

    #[expect(
        clippy::cast_possible_truncation,
        clippy::cast_sign_loss,
        reason = "a packet holds at most seconds of audio, far below u32::MAX ticks"
    )]
    fn step(&self, duration: Duration) -> u32 {
        (duration.as_secs_f64() * f64::from(self.clock_rate)).round() as u32
    }

    /// The cushion the jitter calls for: four times the jitter plus one packet, in range.
    fn wanted(&self, duration: Duration) -> Duration {
        let wanted = Duration::from_secs_f64(self.jitter * 4.0) + duration;
        wanted.clamp(self.range.min, self.range.max)
    }
}

/// How far `timestamp` is past `reference`, in RTP serial-number arithmetic.
fn offset(timestamp: u32, reference: u32) -> i32 {
    timestamp.wrapping_sub(reference).cast_signed()
}

fn silence_then(fill: Duration) -> PlayoutAction {
    if fill.is_zero() {
        PlayoutAction::Queue
    } else {
        PlayoutAction::QueueAfterSilence(fill)
    }
}

fn ms(value: u64) -> Duration {
    Duration::from_millis(value)
}

/// Whether interleaved samples are near-silent (every sample below [`SILENCE_PEAK`]).
pub fn is_silent(samples: &[f32]) -> bool {
    samples.iter().all(|s| s.abs() < SILENCE_PEAK)
}

#[cfg(test)]
mod tests {
    use super::*;

    const RATE: u32 = 48_000;
    const PACKET: Duration = Duration::from_millis(20);
    const TICKS: u32 = 960;

    /// A sender of 20 ms packets at 48 kHz and a device queue that drains in real time.
    #[derive(Debug)]
    struct Sim {
        playout: Playout,
        now: Instant,
        queued: Duration,
        /// Timestamp of the next packet the phone sends.
        timestamp: u32,
        loud_drops: u64,
    }

    impl Sim {
        fn new(range: PlayoutRange) -> Self {
            Self::starting_at(range, 0)
        }

        fn starting_at(range: PlayoutRange, timestamp: u32) -> Self {
            Self {
                playout: Playout::new(range, RATE),
                now: Instant::now(),
                queued: Duration::ZERO,
                timestamp,
                loud_drops: 0,
            }
        }

        fn wait(&mut self, time: Duration) {
            self.now += time;
            self.queued = self.queued.saturating_sub(time);
        }

        /// The phone sends the next packet; it arrives `after` the previous arrival.
        fn packet(&mut self, after: Duration, silent: bool) -> PlayoutAction {
            let timestamp = self.timestamp;
            self.timestamp = self.timestamp.wrapping_add(TICKS);
            self.arrive(after, timestamp, silent)
        }

        /// The phone sends the next packet, which never arrives.
        fn lose(&mut self) {
            self.timestamp = self.timestamp.wrapping_add(TICKS);
        }

        fn arrive(&mut self, after: Duration, timestamp: u32, silent: bool) -> PlayoutAction {
            self.wait(after);
            if !self.playout.admit(timestamp) {
                return PlayoutAction::Drop;
            }
            let action = self.playout.on_packet(Packet {
                now: self.now,
                timestamp,
                queued: self.queued,
                duration: PACKET,
                silent,
            });
            match action {
                PlayoutAction::Queue => self.queued += PACKET,
                PlayoutAction::QueueAfterSilence(silence) => self.queued += silence + PACKET,
                PlayoutAction::Drop if !silent => self.loud_drops += 1,
                PlayoutAction::Drop => {}
            }
            action
        }
    }

    fn voice() -> PlayoutRange {
        PlayoutRange::new(ms(40), ms(80))
    }

    /// A wide adaptive range, for the cushion's moves (music itself now plays at a fixed
    /// latency).
    fn wide() -> PlayoutRange {
        PlayoutRange::new(ms(120), ms(750))
    }

    fn other() -> PlayoutRange {
        PlayoutRange::new(ms(60), ms(250))
    }

    #[test]
    fn stream_ranges_follow_the_audio_type_and_the_phone_latency() {
        let ms = Duration::from_millis;
        let range = PlayoutRange::for_stream;
        assert_eq!(
            range("telephony", false, Some(80)),
            PlayoutRange::new(ms(40), ms(80))
        );
        assert_eq!(
            range("speechRecognition", false, None),
            PlayoutRange::new(ms(40), ms(80))
        );
        assert_eq!(
            range("default", false, None),
            PlayoutRange::new(ms(60), ms(250))
        );
        // Music plays at the phone's latency, so a video's sound matches its picture.
        assert_eq!(
            range("media", true, Some(1000)),
            PlayoutRange::new(ms(1000), ms(1000))
        );
        assert_eq!(
            range("default", true, None),
            range("media", true, Some(1000))
        );
        assert_eq!(
            range("media", true, Some(30)),
            PlayoutRange::new(ms(30), ms(30))
        );
        // Zero means the phone did not say.
        assert_eq!(range("media", true, Some(0)).min, MUSIC_LATENCY);
    }

    #[test]
    fn a_clean_link_keeps_the_minimum() {
        let mut sim = Sim::new(other());
        assert_eq!(
            sim.packet(Duration::ZERO, false),
            PlayoutAction::QueueAfterSilence(ms(60))
        );
        for _ in 0..500 {
            assert_eq!(sim.packet(PACKET, false), PlayoutAction::Queue);
        }
        assert_eq!(sim.playout.target(), ms(60));
        assert_eq!(sim.playout.underruns(), 0);
        assert_eq!(sim.playout.jitter(), Duration::ZERO);
    }

    #[test]
    fn a_lost_packet_is_filled_with_exactly_its_length() {
        let mut sim = Sim::new(other());
        sim.packet(Duration::ZERO, false);
        for _ in 0..9 {
            sim.packet(PACKET, false);
        }
        sim.lose();
        sim.lose();
        assert_eq!(
            sim.packet(PACKET * 3, false),
            PlayoutAction::QueueAfterSilence(ms(40))
        );
        // Still exactly a cushion ahead of the packet: it plays on time.
        assert_eq!(sim.queued, ms(60) + PACKET);
        assert_eq!(sim.playout.concealed(), ms(40));
        assert_eq!(sim.playout.underruns(), 0);
        assert_eq!(sim.playout.jitter(), Duration::ZERO);
        assert_eq!(sim.playout.target(), ms(60));
    }

    #[test]
    fn a_loss_longer_than_the_cushion_counts_the_silence_already_played() {
        let mut sim = Sim::new(other());
        sim.packet(Duration::ZERO, false);
        for _ in 0..9 {
            sim.packet(PACKET, false);
        }
        // 100 ms lost: the 60 ms cushion runs dry 40 ms before the next packet arrives.
        for _ in 0..5 {
            sim.lose();
        }
        assert_eq!(
            sim.packet(PACKET * 6, false),
            PlayoutAction::QueueAfterSilence(ms(60))
        );
        assert_eq!(sim.queued, ms(60) + PACKET);
        assert_eq!(sim.playout.underruns(), 0);
        assert_eq!(sim.playout.target(), ms(60));
    }

    #[test]
    fn steady_loss_neither_grows_the_cushion_nor_adds_gaps() {
        let mut sim = Sim::new(wide());
        sim.packet(Duration::ZERO, false);
        let mut after = PACKET;
        for i in 1..30_000u32 {
            // 1 % loss.
            if i % 100 == 37 {
                sim.lose();
                after += PACKET;
                continue;
            }
            sim.packet(after, false);
            after = PACKET;
        }
        assert_eq!(sim.playout.underruns(), 0);
        assert_eq!(sim.playout.target(), ms(120));
        assert_eq!(sim.playout.concealed(), PACKET * 300);
        assert_eq!(sim.queued, ms(120) + PACKET);
    }

    #[test]
    fn opus_dtx_silence_is_not_an_underrun() {
        let mut sim = Sim::new(voice());
        sim.packet(Duration::ZERO, false);
        for _ in 0..100 {
            sim.packet(PACKET, false);
        }
        // During silence the phone sends one 20 ms packet every 400 ms; the timestamps
        // advance by 400 ms each time.
        for _ in 0..50 {
            for _ in 0..19 {
                sim.lose();
            }
            let action = sim.packet(ms(400), true);
            assert_eq!(action, PlayoutAction::QueueAfterSilence(ms(40)), "{sim:?}");
            assert_eq!(sim.queued, ms(40) + PACKET);
        }
        // Speech resumes on time.
        for _ in 0..19 {
            sim.lose();
        }
        assert_eq!(
            sim.packet(ms(400), false),
            PlayoutAction::QueueAfterSilence(ms(40))
        );
        for _ in 0..50 {
            assert_eq!(sim.packet(PACKET, false), PlayoutAction::Queue);
        }
        assert_eq!(sim.playout.underruns(), 0);
        assert_eq!(sim.playout.jitter(), Duration::ZERO);
        assert_eq!(sim.playout.target(), ms(40));
    }

    #[test]
    fn a_late_packet_grows_the_cushion_and_a_clean_link_shrinks_it_again() {
        let mut sim = Sim::new(other());
        sim.packet(Duration::ZERO, false);
        for _ in 0..10 {
            sim.packet(PACKET, false);
        }
        // A 200 ms stall drains the queue: an underrun.
        let action = sim.packet(ms(200), false);
        assert_eq!(sim.playout.underruns(), 1);
        let grown = sim.playout.target();
        assert!(grown >= ms(100), "{grown:?}");
        assert_eq!(action, PlayoutAction::QueueAfterSilence(grown));
        // The burst that follows the stall is absorbed without dropping.
        for _ in 0..9 {
            assert_ne!(sim.packet(Duration::ZERO, false), PlayoutAction::Drop);
        }
        // A minute of clean packets (some near-silent) brings the cushion back down.
        for i in 0..3000 {
            sim.packet(PACKET, i % 50 == 0);
        }
        assert!(sim.playout.target() < grown, "{:?}", sim.playout.target());
        assert!(sim.playout.target() >= ms(60));
        // And the queue followed it down by dropping near-silent packets only.
        assert_eq!(sim.loud_drops, 0);
        assert!(
            sim.queued <= sim.playout.target() + ms(60),
            "{:?}",
            sim.queued
        );
    }

    #[test]
    fn shrinking_the_cushion_never_drops_loud_audio() {
        let mut sim = Sim::new(wide());
        sim.packet(Duration::ZERO, false);
        // A bad stretch: stalls a little longer than the queue each time, the delayed
        // packets arriving in a burst, and a quiet passage after each.
        for stall in [200, 300, 450, 480] {
            sim.packet(ms(stall), false);
            for _ in 1..stall / 20 {
                sim.packet(Duration::ZERO, false);
            }
            for _ in 0..100 {
                sim.packet(PACKET, true);
            }
        }
        assert_eq!(sim.playout.underruns(), 4);
        assert!(
            sim.playout.target() >= ms(600),
            "{:?}",
            sim.playout.target()
        );
        let high = sim.queued;
        assert!(high >= ms(600), "{high:?}");
        sim.loud_drops = 0;
        // Three minutes of clean, never-quiet music.
        for _ in 0..9000 {
            sim.packet(PACKET, false);
        }
        assert!(sim.playout.target() < ms(250), "{:?}", sim.playout.target());
        assert_eq!(sim.loud_drops, 0);
        // The queue only shrinks in near-silence, so it is still where it was.
        assert_eq!(sim.queued, high);
        // A quiet passage brings it down, by trimming silence rather than dropping audio.
        let (dropped, trimmed) = (sim.playout.dropped(), sim.playout.trimmed());
        for _ in 0..100 {
            sim.packet(PACKET, true);
        }
        assert!(
            sim.queued <= sim.playout.target() + ms(40),
            "{:?}",
            sim.queued
        );
        assert!(sim.playout.trimmed() > trimmed);
        assert_eq!(sim.playout.dropped(), dropped);
    }

    #[test]
    fn a_call_burst_is_capped_near_the_phones_budget() {
        let mut sim = Sim::new(voice());
        sim.packet(Duration::ZERO, false);
        for _ in 0..100 {
            sim.packet(PACKET, false);
        }
        // A 250 ms stall, then the delayed packets arrive at once.
        sim.packet(ms(270), false);
        let mut max_queued = sim.queued;
        for _ in 0..12 {
            sim.packet(Duration::ZERO, false);
            max_queued = max_queued.max(sim.queued);
        }
        for _ in 0..500 {
            sim.packet(PACKET, false);
            max_queued = max_queued.max(sim.queued);
        }
        assert_eq!(voice().hard_cap(PACKET), ms(120));
        assert!(max_queued <= ms(120) + PACKET, "{max_queued:?}");
        assert!(sim.loud_drops > 0);
        assert_eq!(sim.playout.dropped(), sim.loud_drops);
        assert_eq!(sim.playout.trimmed(), 0);
        assert_eq!(wide().hard_cap(PACKET), ms(1000));
    }

    #[test]
    fn a_pause_starts_afresh_without_an_underrun() {
        let mut sim = Sim::new(other());
        sim.packet(Duration::ZERO, false);
        for _ in 0..10 {
            sim.packet(PACKET, false);
        }
        // The phone stops sending for 700 ms and resumes where it left off.
        assert_eq!(
            sim.packet(ms(700), false),
            PlayoutAction::QueueAfterSilence(ms(60))
        );
        // Or resumes with timestamps five seconds on.
        sim.timestamp = sim.timestamp.wrapping_add(RATE * 5);
        assert_eq!(
            sim.packet(Duration::from_secs(2), false),
            PlayoutAction::QueueAfterSilence(ms(60))
        );
        // Or with timestamps restarted from zero.
        sim.timestamp = 0;
        assert_eq!(
            sim.packet(Duration::from_secs(2), false),
            PlayoutAction::QueueAfterSilence(ms(60))
        );
        assert_eq!(sim.packet(PACKET, false), PlayoutAction::Queue);
        assert_eq!(sim.playout.underruns(), 0);
        assert_eq!(sim.playout.jitter(), Duration::ZERO);
        assert_eq!(sim.playout.target(), ms(60));
    }

    #[test]
    fn heard_follows_the_queue_and_waits_out_the_leading_silence() {
        let mut sim = Sim::new(wide());
        let behind = ms(20);
        assert_eq!(sim.playout.heard(sim.queued, behind), None, "nothing yet");
        // The first packet goes in behind a second of silence: nothing of it is heard yet.
        sim.packet(Duration::ZERO, false);
        assert_eq!(sim.playout.heard(sim.queued, behind), None);
        // A second and a half on, the queue still holds a second: the sample heard is half a
        // second (24 000 ticks) into the stream, less what the device holds after the queue.
        for _ in 0..75 {
            sim.packet(PACKET, false);
        }
        let heard = sim.playout.heard(sim.queued, behind).unwrap();
        let expected =
            76 * TICKS - u32::try_from(sim.queued.as_micros() * 48 / 1000).unwrap() - 960;
        assert_eq!(heard, expected);
        // A flush forgets it until the stream starts again.
        sim.playout.reset();
        assert_eq!(sim.playout.heard(sim.queued, behind), None, "after a flush");
    }

    #[test]
    fn a_burst_shows_as_lead() {
        let mut sim = Sim::new(wide());
        sim.packet(Duration::ZERO, false);
        for _ in 0..50 {
            sim.packet(PACKET, false);
        }
        assert_eq!(sim.playout.max_lead(), Duration::ZERO, "real time");
        // Ten packets at once: 200 ms of audio ahead of the clock.
        for _ in 0..10 {
            sim.packet(Duration::ZERO, false);
        }
        assert_eq!(sim.playout.max_lead(), ms(200));
    }

    #[test]
    fn reordered_and_duplicate_packets_are_dropped() {
        let mut sim = Sim::new(other());
        sim.packet(Duration::ZERO, false);
        for _ in 0..5 {
            sim.packet(PACKET, false);
        }
        let duplicate = sim.timestamp.wrapping_sub(TICKS);
        assert_eq!(sim.arrive(ms(1), duplicate, false), PlayoutAction::Drop);
        // Packet 7 overtakes packet 6: 6's slot is filled, and 6 is dropped when it comes.
        let six = sim.timestamp;
        sim.lose();
        assert_eq!(
            sim.packet(ms(39), false),
            PlayoutAction::QueueAfterSilence(PACKET)
        );
        assert_eq!(sim.arrive(ms(1), six, false), PlayoutAction::Drop);
        // on_packet refuses them too, if the caller decoded without asking first.
        let action = sim.playout.on_packet(Packet {
            now: sim.now,
            timestamp: six,
            queued: sim.queued,
            duration: PACKET,
            silent: false,
        });
        assert_eq!(action, PlayoutAction::Drop);
        assert_eq!(sim.playout.late(), 3);
        assert_eq!(sim.playout.dropped(), 0);
        assert_eq!(sim.playout.underruns(), 0);
    }

    #[test]
    fn timestamps_wrap_around() {
        let mut sim = Sim::starting_at(other(), u32::MAX - 5 * TICKS + 1);
        sim.packet(Duration::ZERO, false);
        for _ in 0..20 {
            assert_eq!(sim.packet(PACKET, false), PlayoutAction::Queue);
        }
        sim.lose();
        assert_eq!(
            sim.packet(PACKET * 2, false),
            PlayoutAction::QueueAfterSilence(PACKET)
        );
        assert_eq!(sim.playout.underruns(), 0);
        assert_eq!(sim.playout.late(), 0);
        assert_eq!(sim.playout.jitter(), Duration::ZERO);
    }

    #[test]
    fn jitter_raises_the_cushion_before_any_gap() {
        let mut sim = Sim::new(other());
        sim.packet(Duration::ZERO, false);
        // Packets alternate 5 ms and 35 ms apart: 15 ms of jitter, no gap at 60 ms.
        for i in 0..400 {
            let after = if i % 2 == 0 { ms(5) } else { ms(35) };
            sim.packet(after, i % 10 == 0);
        }
        assert_eq!(sim.playout.underruns(), 0);
        assert!(sim.playout.jitter() > ms(10), "{:?}", sim.playout.jitter());
        assert!(sim.playout.target() >= ms(70), "{:?}", sim.playout.target());
        // The extra cushion went in before near-silent packets.
        assert!(
            sim.queued >= sim.playout.target().saturating_sub(ms(40)),
            "{:?}",
            sim.queued
        );
        assert_eq!(sim.loud_drops, 0);
    }

    #[test]
    fn a_nearly_empty_queue_reading_counts_as_starved() {
        let mut playout = Playout::new(other(), RATE);
        playout.set_starved_below(ms(10));
        let start = Instant::now();
        let packet = |at: u64, index: u32, queued: Duration| Packet {
            now: start + ms(at),
            timestamp: index * TICKS,
            queued,
            duration: PACKET,
            silent: false,
        };
        playout.on_packet(packet(0, 0, Duration::ZERO));
        // The second packet is 150 ms late; the backend still reports 2 ms queued.
        let action = playout.on_packet(packet(170, 1, ms(2)));
        assert_eq!(playout.underruns(), 1);
        assert_eq!(action, PlayoutAction::QueueAfterSilence(playout.target()));
    }

    #[test]
    fn the_cushion_stays_in_range() {
        let mut playout = Playout::new(voice(), RATE);
        let mut now = Instant::now();
        let mut timestamp = 0u32;
        let mut packet = |now: Instant| {
            timestamp = timestamp.wrapping_add(TICKS);
            Packet {
                now,
                timestamp,
                queued: Duration::ZERO,
                duration: PACKET,
                silent: false,
            }
        };
        playout.on_packet(packet(now));
        for _ in 0..10 {
            now += ms(300);
            playout.on_packet(packet(now));
        }
        assert_eq!(playout.target(), ms(80));
        assert_eq!(PlayoutRange::new(ms(90), ms(50)).max, ms(90));
        assert!(is_silent(&[0.001, -0.002]));
        assert!(!is_silent(&[0.001, 0.5]));
    }
}
