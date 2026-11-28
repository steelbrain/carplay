//! Link synchronization payload (carried by SYN packets).
//!
//! ```text
//! version(1) max_outstanding(1) max_packet_len(2) retransmit_timeout_ms(2)
//! cumulative_ack_timeout_ms(2) max_retransmissions(1) max_cumulative_acks(1)
//! { session_id(1) session_type(1) session_version(1) }*
//! ```
//! Multi-byte fields are big-endian.

use bytes::{BufMut, Bytes, BytesMut};

/// The kind of traffic a session carries.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum SessionType {
    /// Control session: iAP2 control messages.
    Control,
    /// File transfer session.
    FileTransfer,
    /// External Accessory (app protocol) session.
    ExternalAccessory,
    /// A type this implementation does not know.
    Other(u8),
}

impl SessionType {
    /// Wire value.
    pub const fn to_byte(self) -> u8 {
        match self {
            Self::Control => 0,
            Self::FileTransfer => 1,
            Self::ExternalAccessory => 2,
            Self::Other(b) => b,
        }
    }

    /// Parses a wire value.
    pub const fn from_byte(b: u8) -> Self {
        match b {
            0 => Self::Control,
            1 => Self::FileTransfer,
            2 => Self::ExternalAccessory,
            other => Self::Other(other),
        }
    }
}

/// One session declared during link sync.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct SessionDescriptor {
    /// Session identifier used in packet headers. Must be non-zero.
    pub id: u8,
    /// What the session carries.
    pub kind: SessionType,
    /// Session protocol version.
    pub version: u8,
}

/// Link parameters a side proposes or accepts.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SyncParams {
    /// Link protocol version.
    pub version: u8,
    /// How many unacknowledged packets the sender of these params can receive.
    pub max_outstanding_packets: u8,
    /// Largest packet (header included) the sender of these params can receive.
    pub max_packet_len: u16,
    /// Retransmission timeout in milliseconds.
    pub retransmit_timeout_ms: u16,
    /// Cumulative acknowledgement timeout in milliseconds.
    pub cumulative_ack_timeout_ms: u16,
    /// Retransmissions before the link is considered dead.
    pub max_retransmissions: u8,
    /// Packets that may be received before an acknowledgement must be sent.
    pub max_cumulative_acks: u8,
    /// Sessions carried on the link.
    pub sessions: Vec<SessionDescriptor>,
}

/// Fixed part of the sync payload.
const FIXED_LEN: usize = 10;

/// The only link protocol version in use.
pub const LINK_VERSION: u8 = 1;
/// Session identifier this implementation declares for the control session.
pub const CONTROL_SESSION_ID: u8 = 10;
/// Session identifier this implementation declares for the file transfer session.
pub const FILE_TRANSFER_SESSION_ID: u8 = 12;
/// File transfer session version: 2 adds the file type to Setup, which Now Playing artwork
/// needs.
pub const FILE_TRANSFER_SESSION_VERSION: u8 = 2;

/// Errors parsing a sync payload.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum SyncParseError {
    /// The payload is shorter than the fixed fields.
    #[error("link sync payload too short ({0} bytes)")]
    TooShort(usize),
    /// The session list is not a multiple of three bytes.
    #[error("link sync session list has a trailing partial entry")]
    PartialSession,
}

impl SyncParams {
    /// The accessory's default parameters over Bluetooth (RFCOMM).
    ///
    /// Window 4, maximum packet 65535 bytes, retransmission timeout 1500 ms, cumulative-ACK
    /// timeout 100 ms, 5 retransmissions, 2 cumulative ACKs: the values a working open
    /// receiver uses. iOS accepts a wide range of values here.
    ///
    /// Only the control session (id 10, type 0, version 1) is declared. The External
    /// Accessory session is left out on purpose: nothing here serves it, the identification
    /// message declares no External Accessory protocols, and a shipping wireless CarPlay
    /// accessory declares only its control session and is accepted. Declaring a session
    /// invites the device to open it and wait for answers that would never come. The
    /// accessory adds the file transfer session ([`SyncParams::with_file_transfer`]) when it
    /// asks for Now Playing artwork.
    pub fn bluetooth_default() -> Self {
        Self {
            version: LINK_VERSION,
            max_outstanding_packets: 4,
            max_packet_len: u16::MAX,
            retransmit_timeout_ms: 1500,
            cumulative_ack_timeout_ms: 100,
            max_retransmissions: 5,
            max_cumulative_acks: 2,
            sessions: vec![SessionDescriptor {
                id: CONTROL_SESSION_ID,
                kind: SessionType::Control,
                version: 1,
            }],
        }
    }

    /// Parameters for iAP2 tunnelled inside an AirPlay stream (the "zero-ACK" profile).
    ///
    /// All four timers and counters are zero, which switches off link acknowledgements and
    /// retransmission because the tunnel is already reliable. The control session is
    /// declared with version 2, as reference implementations do in the tunnel. The window
    /// is 127, the largest value peers clamp to: this profile sends no pure ACKs, so a peer
    /// that still counted outstanding packets must not be throttled by a small window.
    pub fn zero_ack() -> Self {
        Self {
            version: LINK_VERSION,
            max_outstanding_packets: 127,
            max_packet_len: u16::MAX,
            retransmit_timeout_ms: 0,
            cumulative_ack_timeout_ms: 0,
            max_retransmissions: 0,
            max_cumulative_acks: 0,
            sessions: vec![SessionDescriptor {
                id: CONTROL_SESSION_ID,
                kind: SessionType::Control,
                version: 2,
            }],
        }
    }

    /// These parameters plus the file transfer session (id 12, type 1, version 2), unless a
    /// file transfer session is already declared.
    #[must_use]
    pub fn with_file_transfer(mut self) -> Self {
        if self.file_transfer_session().is_none() {
            self.sessions.push(SessionDescriptor {
                id: FILE_TRANSFER_SESSION_ID,
                kind: SessionType::FileTransfer,
                version: FILE_TRANSFER_SESSION_VERSION,
            });
        }
        self
    }

    /// True when all four timers and counters are zero: no link-level acknowledgements or
    /// retransmissions (the "zero-ACK" profile).
    pub fn is_zero_ack(&self) -> bool {
        self.retransmit_timeout_ms == 0
            && self.cumulative_ack_timeout_ms == 0
            && self.max_retransmissions == 0
            && self.max_cumulative_acks == 0
    }

    /// Serializes to a SYN payload.
    pub fn encode(&self) -> Bytes {
        let mut out = BytesMut::with_capacity(FIXED_LEN + 3 * self.sessions.len());
        out.put_u8(self.version);
        out.put_u8(self.max_outstanding_packets);
        out.put_u16(self.max_packet_len);
        out.put_u16(self.retransmit_timeout_ms);
        out.put_u16(self.cumulative_ack_timeout_ms);
        out.put_u8(self.max_retransmissions);
        out.put_u8(self.max_cumulative_acks);
        for session in &self.sessions {
            out.put_u8(session.id);
            out.put_u8(session.kind.to_byte());
            out.put_u8(session.version);
        }
        out.freeze()
    }

    /// Parses a SYN payload.
    pub fn decode(payload: &[u8]) -> Result<Self, SyncParseError> {
        if payload.len() < FIXED_LEN {
            return Err(SyncParseError::TooShort(payload.len()));
        }
        let (fixed, sessions) = payload.split_at(FIXED_LEN);
        let (entries, rest) = sessions.as_chunks::<3>();
        if !rest.is_empty() {
            return Err(SyncParseError::PartialSession);
        }
        Ok(Self {
            version: fixed[0],
            max_outstanding_packets: fixed[1],
            max_packet_len: u16::from_be_bytes([fixed[2], fixed[3]]),
            retransmit_timeout_ms: u16::from_be_bytes([fixed[4], fixed[5]]),
            cumulative_ack_timeout_ms: u16::from_be_bytes([fixed[6], fixed[7]]),
            max_retransmissions: fixed[8],
            max_cumulative_acks: fixed[9],
            sessions: entries
                .iter()
                .map(|s| SessionDescriptor {
                    id: s[0],
                    kind: SessionType::from_byte(s[1]),
                    version: s[2],
                })
                .collect(),
        })
    }

    /// The control session, if declared.
    pub fn control_session(&self) -> Option<&SessionDescriptor> {
        self.sessions
            .iter()
            .find(|s| s.kind == SessionType::Control)
    }

    /// The first file transfer session, if declared.
    pub fn file_transfer_session(&self) -> Option<&SessionDescriptor> {
        self.sessions
            .iter()
            .find(|s| s.kind == SessionType::FileTransfer)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample() -> SyncParams {
        SyncParams {
            version: 1,
            max_outstanding_packets: 5,
            max_packet_len: 4096,
            retransmit_timeout_ms: 2000,
            cumulative_ack_timeout_ms: 22,
            max_retransmissions: 30,
            max_cumulative_acks: 3,
            sessions: vec![
                SessionDescriptor {
                    id: 10,
                    kind: SessionType::Control,
                    version: 1,
                },
                SessionDescriptor {
                    id: 11,
                    kind: SessionType::ExternalAccessory,
                    version: 1,
                },
            ],
        }
    }

    #[test]
    fn encodes_exact_bytes() {
        assert_eq!(
            sample().encode().as_ref(),
            [
                0x01, 0x05, 0x10, 0x00, 0x07, 0xD0, 0x00, 0x16, 0x1E, 0x03, // fixed
                0x0A, 0x00, 0x01, 0x0B, 0x02, 0x01, // sessions
            ]
        );
    }

    #[test]
    fn round_trips() {
        let params = sample();
        assert_eq!(SyncParams::decode(&params.encode()), Ok(params));
    }

    #[test]
    fn session_types_round_trip_every_value() {
        for byte in 0..=u8::MAX {
            assert_eq!(SessionType::from_byte(byte).to_byte(), byte);
        }
        for (kind, byte) in [
            (SessionType::Control, 0),
            (SessionType::FileTransfer, 1),
            (SessionType::ExternalAccessory, 2),
            (SessionType::Other(3), 3),
        ] {
            assert_eq!(kind.to_byte(), byte);
            assert_eq!(SessionType::from_byte(byte), kind);
        }
    }

    #[test]
    fn session_list_lengths() {
        let bare = SyncParams {
            sessions: Vec::new(),
            ..sample()
        };
        let bytes = bare.encode();
        assert_eq!(bytes.as_ref(), hex::decode("0105100007d000161e03").unwrap());
        assert_eq!(SyncParams::decode(&bytes), Ok(bare));
        assert_eq!(
            SyncParams::decode(&bytes[..9]),
            Err(SyncParseError::TooShort(9))
        );
        for partial in [&[0x0A][..], &[0x0A, 0x00]] {
            assert_eq!(
                SyncParams::decode(&[bytes.as_ref(), partial].concat()),
                Err(SyncParseError::PartialSession)
            );
        }
        // Every possible session ID and type, version 255.
        let all = SyncParams {
            sessions: (0..=u8::MAX)
                .map(|id| SessionDescriptor {
                    id,
                    kind: SessionType::from_byte(id),
                    version: u8::MAX,
                })
                .collect(),
            ..sample()
        };
        let bytes = all.encode();
        assert_eq!(bytes.len(), FIXED_LEN + 3 * 256);
        assert_eq!(SyncParams::decode(&bytes), Ok(all));
    }

    #[test]
    fn rejects_malformed() {
        assert_eq!(
            SyncParams::decode(&[1, 2, 3]),
            Err(SyncParseError::TooShort(3))
        );
        let mut bytes = sample().encode().to_vec();
        bytes.push(0x0C);
        assert_eq!(
            SyncParams::decode(&bytes),
            Err(SyncParseError::PartialSession)
        );
    }

    #[test]
    fn bluetooth_default_matches_suggested_bytes() {
        let params = SyncParams::bluetooth_default();
        assert_eq!(
            params.encode().as_ref(),
            [
                0x01, 0x04, 0xFF, 0xFF, 0x05, 0xDC, 0x00, 0x64, 0x05, 0x02, // fixed
                0x0A, 0x00, 0x01, // control session 10, version 1
            ]
        );
        assert!(!params.is_zero_ack());
    }

    #[test]
    fn zero_ack_profile_bytes() {
        let params = SyncParams::zero_ack();
        assert_eq!(
            params.encode().as_ref(),
            [
                0x01, 0x7F, 0xFF, 0xFF, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, // fixed
                0x0A, 0x00, 0x02, // control session 10, version 2
            ]
        );
        assert!(params.is_zero_ack());
    }

    #[test]
    fn decodes_captured_sync_payloads() {
        // A head unit's SYN payload.
        let raw = hex::decode("0140200003e800321e14010002020101").unwrap();
        let ivi = SyncParams::decode(&raw).unwrap();
        assert_eq!(ivi.max_outstanding_packets, 64);
        assert_eq!(ivi.max_packet_len, 8192);
        assert_eq!(ivi.retransmit_timeout_ms, 1000);
        assert_eq!(ivi.cumulative_ack_timeout_ms, 50);
        assert_eq!(ivi.max_retransmissions, 30);
        assert_eq!(ivi.max_cumulative_acks, 20);
        assert_eq!(
            ivi.sessions,
            vec![
                SessionDescriptor {
                    id: 1,
                    kind: SessionType::Control,
                    version: 2
                },
                SessionDescriptor {
                    id: 2,
                    kind: SessionType::FileTransfer,
                    version: 1
                },
            ]
        );
        assert_eq!(ivi.encode().as_ref(), raw.as_slice());

        // smartBox SYN payload: window 1, 128-byte packets, control session only.
        let raw = hex::decode("01010080140b10171003010002").unwrap();
        let smartbox = SyncParams::decode(&raw).unwrap();
        assert_eq!(smartbox.max_outstanding_packets, 1);
        assert_eq!(smartbox.max_packet_len, 128);
        assert_eq!(smartbox.retransmit_timeout_ms, 5131);
        assert_eq!(smartbox.cumulative_ack_timeout_ms, 4119);
        assert_eq!(smartbox.control_session().map(|s| s.id), Some(1));
        assert_eq!(smartbox.encode().as_ref(), raw.as_slice());
    }

    #[test]
    fn finds_control_session() {
        assert_eq!(sample().control_session().map(|s| s.id), Some(10));
        assert_eq!(sample().file_transfer_session(), None);
    }

    #[test]
    fn adds_the_file_transfer_session_once() {
        let params = SyncParams::bluetooth_default().with_file_transfer();
        assert_eq!(
            params.encode().as_ref(),
            [
                0x01, 0x04, 0xFF, 0xFF, 0x05, 0xDC, 0x00, 0x64, 0x05, 0x02, // fixed
                0x0A, 0x00, 0x01, // control session 10, version 1
                0x0C, 0x01, 0x02, // file transfer session 12, version 2
            ]
        );
        assert_eq!(params.clone().with_file_transfer(), params);
        assert_eq!(params.file_transfer_session().map(|s| s.id), Some(12));
    }
}
