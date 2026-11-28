//! NTP-style timing exchange (RTCP-like packet types 0xD2 request / 0xD3 response).
//!
//! ```text
//! 0      0x80
//! 1      0xD2 request | 0xD3 response
//! 2..4   0x0007
//! 4..8   zero
//! 8..16  originate timestamp (NTP 32.32)
//! 16..24 receive timestamp
//! 24..32 transmit timestamp
//! ```
//! Both ends answer requests; the receiver also polls the phone to learn the offset between
//! the phone's clock (used in screen and HID timestamps) and its own.

use std::time::{Duration, SystemTime, UNIX_EPOCH};

/// Packet length.
pub const PACKET_LEN: usize = 32;
/// Request packet type.
pub const TYPE_REQUEST: u8 = 0xD2;
/// Response packet type.
pub const TYPE_RESPONSE: u8 = 0xD3;
/// Seconds between 1900-01-01 (NTP epoch) and 1970-01-01.
const NTP_UNIX_OFFSET: u64 = 2_208_988_800;

/// An NTP 32.32 fixed-point timestamp.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Default)]
pub struct NtpTime(pub u64);

impl NtpTime {
    /// The current wall-clock time.
    pub fn now() -> Self {
        let since_epoch = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default();
        Self::from_unix(since_epoch)
    }

    /// Converts a duration since the Unix epoch.
    pub fn from_unix(since_epoch: Duration) -> Self {
        let seconds = since_epoch.as_secs() + NTP_UNIX_OFFSET;
        let fraction = (u64::from(since_epoch.subsec_nanos()) << 32) / 1_000_000_000;
        Self((seconds << 32) | fraction)
    }

    /// Signed difference `self - other` in nanoseconds.
    pub fn diff_nanos(self, other: Self) -> i128 {
        let delta = i128::from(self.0) - i128::from(other.0);
        (delta * 1_000_000_000) >> 32
    }

    /// Adds a signed number of nanoseconds.
    #[must_use]
    pub fn add_nanos(self, nanos: i128) -> Self {
        let delta = (nanos << 32) / 1_000_000_000;
        let value = i128::from(self.0).saturating_add(delta);
        Self(u64::try_from(value.max(0)).unwrap_or(u64::MAX))
    }
}

/// A timing packet.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TimingPacket {
    /// Request (0xD2) or response (0xD3).
    pub kind: u8,
    /// Originate timestamp.
    pub originate: NtpTime,
    /// Receive timestamp.
    pub receive: NtpTime,
    /// Transmit timestamp.
    pub transmit: NtpTime,
}

impl TimingPacket {
    /// A request stamped with `now`.
    pub fn request(now: NtpTime) -> Self {
        Self {
            kind: TYPE_REQUEST,
            originate: NtpTime::default(),
            receive: NtpTime::default(),
            transmit: now,
        }
    }

    /// The response to this request, received at `received` and sent at `now`.
    #[must_use]
    pub fn respond(&self, received: NtpTime, now: NtpTime) -> Self {
        Self {
            kind: TYPE_RESPONSE,
            originate: self.transmit,
            receive: received,
            transmit: now,
        }
    }

    /// Serializes.
    pub fn encode(&self) -> [u8; PACKET_LEN] {
        let mut out = [0u8; PACKET_LEN];
        out[0] = 0x80;
        out[1] = self.kind;
        out[2..4].copy_from_slice(&7u16.to_be_bytes());
        out[8..16].copy_from_slice(&self.originate.0.to_be_bytes());
        out[16..24].copy_from_slice(&self.receive.0.to_be_bytes());
        out[24..32].copy_from_slice(&self.transmit.0.to_be_bytes());
        out
    }

    /// Parses a datagram; `None` if it is not a timing packet.
    pub fn decode(datagram: &[u8]) -> Option<Self> {
        let bytes: &[u8; PACKET_LEN] = datagram.get(..PACKET_LEN)?.try_into().ok()?;
        let kind = bytes[1] & 0x7F | 0x80;
        if bytes[0] & 0xC0 != 0x80 || (kind != TYPE_REQUEST && kind != TYPE_RESPONSE) {
            return None;
        }
        let read = |offset: usize| {
            let mut b = [0u8; 8];
            b.copy_from_slice(&bytes[offset..offset + 8]);
            NtpTime(u64::from_be_bytes(b))
        };
        Some(Self {
            kind,
            originate: read(8),
            receive: read(16),
            transmit: read(24),
        })
    }
}

/// Tracks the offset between the phone's clock and ours from timing round trips.
#[derive(Debug, Default, Clone)]
pub struct ClockSync {
    /// Best estimate of `phone - local` in nanoseconds, from the lowest-delay sample.
    offset_nanos: Option<i128>,
    best_delay_nanos: Option<i128>,
    samples: u32,
}

impl ClockSync {
    /// Folds in a response to one of our requests, received at `t4`.
    pub fn add_response(&mut self, response: &TimingPacket, t4: NtpTime) {
        let (t1, t2, t3) = (response.originate, response.receive, response.transmit);
        let delay = t4.diff_nanos(t1) - t3.diff_nanos(t2);
        let offset = i128::midpoint(t2.diff_nanos(t1), t3.diff_nanos(t4));
        // Counted for as long as responses come, from anyone who finds the port.
        self.samples = self.samples.wrapping_add(1);
        // Prefer the sample with the shortest round trip; let it age out slowly so a drifting
        // clock is still tracked.
        let better = self
            .best_delay_nanos
            .is_none_or(|best| delay <= best || self.samples.is_multiple_of(16));
        if better && delay >= 0 {
            self.best_delay_nanos = Some(delay);
            self.offset_nanos = Some(offset);
        }
    }

    /// `phone - local` in nanoseconds, once at least one sample arrived.
    pub fn offset_nanos(&self) -> Option<i128> {
        self.offset_nanos
    }

    /// The phone's clock now, if synchronized.
    pub fn phone_now(&self) -> Option<NtpTime> {
        self.offset_nanos
            .map(|offset| NtpTime::now().add_nanos(offset))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn encodes_exact_layout() {
        let packet = TimingPacket::request(NtpTime(0x0102_0304_0506_0708));
        let bytes = packet.encode();
        assert_eq!(&bytes[..4], &[0x80, 0xD2, 0x00, 0x07]);
        assert_eq!(&bytes[24..], &[1, 2, 3, 4, 5, 6, 7, 8]);
        assert_eq!(TimingPacket::decode(&bytes), Some(packet));
        assert_eq!(TimingPacket::decode(&bytes[..31]), None);
    }

    #[test]
    fn response_copies_transmit_into_originate() {
        let request = TimingPacket::request(NtpTime(100));
        let response = request.respond(NtpTime(200), NtpTime(300));
        assert_eq!(response.kind, TYPE_RESPONSE);
        assert_eq!(response.originate, NtpTime(100));
        assert_eq!(response.receive, NtpTime(200));
        assert_eq!(response.transmit, NtpTime(300));
    }

    #[test]
    fn clock_sync_recovers_offset() {
        // Phone clock is 5 s ahead; one-way delay 2 ms each way.
        let local = NtpTime::from_unix(Duration::from_secs(1_700_000_000));
        let phone_offset = 5_000_000_000i128;
        let t1 = local;
        let t2 = t1.add_nanos(2_000_000 + phone_offset);
        let t3 = t2.add_nanos(100_000);
        let t4 = t1.add_nanos(4_100_000);
        let mut sync = ClockSync::default();
        sync.add_response(
            &TimingPacket {
                kind: TYPE_RESPONSE,
                originate: t1,
                receive: t2,
                transmit: t3,
            },
            t4,
        );
        let offset = sync.offset_nanos().unwrap();
        assert!((offset - phone_offset).abs() < 1_000, "offset {offset}");
    }

    /// The responses counted wrap instead of overflowing (a panic with overflow checks).
    #[test]
    fn clock_sync_counts_responses_without_end() {
        let t = NtpTime::from_unix(Duration::from_secs(1_700_000_000));
        let response = TimingPacket {
            kind: TYPE_RESPONSE,
            originate: t,
            receive: t,
            transmit: t,
        };
        let mut sync = ClockSync {
            samples: u32::MAX,
            ..ClockSync::default()
        };
        sync.add_response(&response, t);
        assert_eq!(sync.samples, 0);
        assert_eq!(sync.offset_nanos(), Some(0));
    }

    #[test]
    fn ntp_time_conversion() {
        let t = NtpTime::from_unix(Duration::new(0, 500_000_000));
        assert_eq!(t.0 >> 32, NTP_UNIX_OFFSET);
        assert_eq!(t.0 & 0xFFFF_FFFF, 0x8000_0000);
    }
}
