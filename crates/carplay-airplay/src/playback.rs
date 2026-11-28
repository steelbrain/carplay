//! Where audio playback is, for the phone's `POST /feedback`.
//!
//! The phone may show a video's picture on its own screen while the receiver plays the sound
//! (Instagram, YouTube). To keep the two together, as it does for Bluetooth headphones, it
//! needs to know when each sample is heard. A receiver tells it in the reply to the
//! `POST /feedback` the phone sends every second: for each RTP audio stream, the sample being
//! heard (`sampleTime`, an RTP timestamp), when on the phone's clock (`timestamp`, NTP 32.32,
//! through the timing exchange) and on the receiver's own monotonic clock
//! (`timestampRawNs`), with the stream's `type`, `sr` (its sample rate, a real) and
//! `streamConnectionID`.
//!
//! The platform's audio output fills a [`PlaybackClock`] as it plays; the session reads it
//! when the phone asks. A stream with nothing heard yet (still in the silence before its
//! first sample) or whose last report is stale is left out of the reply.

use std::collections::HashMap;
use std::sync::{Mutex, PoisonError};
use std::time::{Duration, Instant};

use plist::{Dictionary, Value};

use crate::session::StreamId;
use crate::timing::NtpTime;

/// A report older than this is not carried on: playback stalled or the stream stopped.
const STALE: Duration = Duration::from_secs(2);

/// The sample being heard at one instant.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Heard {
    /// The RTP timestamp of the sample at the output.
    pub timestamp: u32,
    /// When it was there.
    pub at: Instant,
    /// The stream's RTP clock rate (its sample rate).
    pub sample_rate: u32,
}

impl Heard {
    /// The sample heard at `now`, carried on at the sample rate from this report; `None` if
    /// the report is older than two seconds or from the future.
    pub fn at_time(&self, now: Instant) -> Option<u32> {
        let elapsed = now.checked_duration_since(self.at)?;
        if elapsed > STALE {
            return None;
        }
        let samples = elapsed.as_nanos() * u128::from(self.sample_rate) / 1_000_000_000;
        // At most two seconds of samples: far below u32::MAX.
        Some(
            self.timestamp
                .wrapping_add(u32::try_from(samples).unwrap_or(u32::MAX)),
        )
    }
}

/// The latest [`Heard`] of each audio stream, shared between the audio output (which sets it)
/// and the session (which reports it). Get it from [`crate::server::Receiver::playback_clock`].
#[derive(Debug, Default)]
pub struct PlaybackClock {
    streams: Mutex<HashMap<StreamId, Heard>>,
}

impl PlaybackClock {
    fn lock(&self) -> std::sync::MutexGuard<'_, HashMap<StreamId, Heard>> {
        self.streams.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Records what `stream` is playing.
    pub fn set(&self, stream: StreamId, heard: Heard) {
        self.lock().insert(stream, heard);
    }

    /// Forgets `stream` (closed, flushed, or back in silence before its first sample).
    pub fn clear(&self, stream: StreamId) {
        self.lock().remove(&stream);
    }

    /// Forgets every stream.
    pub fn clear_all(&self) {
        self.lock().clear();
    }

    /// The latest report for `stream`.
    pub fn get(&self, stream: StreamId) -> Option<Heard> {
        self.lock().get(&stream).copied()
    }
}

/// One stream's entry in the `/feedback` reply.
pub(crate) fn feedback_entry(
    stream_type: i64,
    connection_id: &Value,
    sample_rate: u32,
    sample_time: u32,
    phone_time: NtpTime,
    raw_ns: u64,
) -> Dictionary {
    let mut entry = Dictionary::new();
    entry.insert("type".into(), Value::Integer(stream_type.into()));
    entry.insert("sr".into(), Value::Real(f64::from(sample_rate)));
    entry.insert("streamConnectionID".into(), connection_id.clone());
    entry.insert(
        "sampleTime".into(),
        Value::Integer(u64::from(sample_time).into()),
    );
    entry.insert("timestamp".into(), Value::Integer(phone_time.0.into()));
    entry.insert("timestampRawNs".into(), Value::Integer(raw_ns.into()));
    entry
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_report_is_carried_on_at_the_sample_rate_and_goes_stale() {
        let at = Instant::now();
        let heard = Heard {
            timestamp: u32::MAX - 100,
            at,
            sample_rate: 48_000,
        };
        assert_eq!(heard.at_time(at), Some(u32::MAX - 100));
        // Half a second on, wrapping past zero.
        assert_eq!(heard.at_time(at + Duration::from_millis(500)), Some(23_899));
        assert_eq!(heard.at_time(at + Duration::from_secs(3)), None, "stale");
        let later = Heard {
            at: at + Duration::from_secs(1),
            ..heard
        };
        assert_eq!(later.at_time(at), None, "a report from the future");
    }

    #[test]
    fn the_clock_keeps_the_latest_report_per_stream() {
        let clock = PlaybackClock::default();
        let at = Instant::now();
        let heard = |timestamp| Heard {
            timestamp,
            at,
            sample_rate: 44_100,
        };
        clock.set(StreamId(1), heard(10));
        clock.set(StreamId(1), heard(20));
        clock.set(StreamId(2), heard(30));
        assert_eq!(clock.get(StreamId(1)), Some(heard(20)));
        clock.clear(StreamId(1));
        assert_eq!(clock.get(StreamId(1)), None);
        clock.clear_all();
        assert_eq!(clock.get(StreamId(2)), None);
    }

    #[test]
    fn the_entry_has_the_keys_a_car_sends() {
        // The values of a car's first report.
        let entry = feedback_entry(
            102,
            &Value::Integer(8_927_273_485_676_933_238_u64.into()),
            44_100,
            0,
            NtpTime(8_959_300_398_072_212_441),
            10_000_000,
        );
        assert_eq!(entry.get("type"), Some(&Value::Integer(102.into())));
        assert_eq!(entry.get("sr"), Some(&Value::Real(44_100.0)));
        assert_eq!(
            entry.get("streamConnectionID"),
            Some(&Value::Integer(8_927_273_485_676_933_238_u64.into()))
        );
        assert_eq!(entry.get("sampleTime"), Some(&Value::Integer(0.into())));
        assert_eq!(
            entry.get("timestamp"),
            Some(&Value::Integer(8_959_300_398_072_212_441_u64.into()))
        );
        assert_eq!(
            entry.get("timestampRawNs"),
            Some(&Value::Integer(10_000_000.into()))
        );
        assert_eq!(entry.len(), 6);
    }
}
