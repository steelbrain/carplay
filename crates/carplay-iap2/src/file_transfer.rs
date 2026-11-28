//! The file transfer session (link session type 1), receive side.
//!
//! The device sends files, such as Now Playing artwork, as datagrams on a link session of
//! type 1. Every datagram is `transfer_id(1) | type(1) | payload`:
//!
//! ```text
//! device    Setup      [id 04 | file size u64 | file type u16 (session v2) | setup data]
//! accessory Start      [id 01]
//! device    FirstData  [id 80 | bytes], Data [id 00 | bytes]..., LastData [id 40 | bytes]
//!           or FirstAndOnlyData [id C0 | bytes]
//! accessory Success    [id 05]  (or Failure [id 06]; either side may Cancel [id 02])
//! ```
//!
//! [`Receiver`] is sans-IO: hand it each datagram and send the reply it returns on the same
//! session. [`data_datagrams`] cuts a file into data datagrams for the sending side (the
//! simulated device).

use std::collections::VecDeque;

use bytes::{BufMut, Bytes, BytesMut};
use tracing::debug;

/// Datagram header: transfer identifier and type.
pub const DATAGRAM_HEADER_LEN: usize = 2;
/// Largest file [`Receiver::new`] accepts (16 MiB).
pub const DEFAULT_MAX_FILE_SIZE: u64 = 16 * 1024 * 1024;
/// Transfers kept in progress at once; a new Setup beyond this drops the oldest.
const MAX_CONCURRENT_TRANSFERS: usize = 8;
/// Initial buffer size cap, so a large declared size does not allocate up front.
const MAX_PREALLOCATION: usize = 256 * 1024;
/// Setup payload: file size (8) and, from session version 2, file type (2).
const SETUP_SIZE_LEN: usize = 8;

/// The datagram type (second byte).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[cfg_attr(
    feature = "serde",
    derive(serde::Serialize),
    serde(rename_all = "camelCase")
)]
pub enum DatagramKind {
    /// 0x00: a middle piece of the file.
    Data,
    /// 0x01: the receiver is ready for the data.
    Start,
    /// 0x02: either side abandons the transfer.
    Cancel,
    /// 0x03: the receiver asks the sender to wait for the next Start.
    Pause,
    /// 0x04: the sender announces a file.
    Setup,
    /// 0x05: the receiver got the whole file.
    Success,
    /// 0x06: the receiver could not take the file.
    Failure,
    /// 0x40: the last piece.
    LastData,
    /// 0x80: the first piece.
    FirstData,
    /// 0xC0: the whole file in one piece.
    FirstAndOnlyData,
    /// A value no source names.
    Other(u8),
}

impl DatagramKind {
    /// Wire value.
    pub const fn to_byte(self) -> u8 {
        match self {
            Self::Data => 0x00,
            Self::Start => 0x01,
            Self::Cancel => 0x02,
            Self::Pause => 0x03,
            Self::Setup => 0x04,
            Self::Success => 0x05,
            Self::Failure => 0x06,
            Self::LastData => 0x40,
            Self::FirstData => 0x80,
            Self::FirstAndOnlyData => 0xC0,
            Self::Other(value) => value,
        }
    }

    /// Parses a wire value.
    pub const fn from_byte(value: u8) -> Self {
        match value {
            0x00 => Self::Data,
            0x01 => Self::Start,
            0x02 => Self::Cancel,
            0x03 => Self::Pause,
            0x04 => Self::Setup,
            0x05 => Self::Success,
            0x06 => Self::Failure,
            0x40 => Self::LastData,
            0x80 => Self::FirstData,
            0xC0 => Self::FirstAndOnlyData,
            other => Self::Other(other),
        }
    }
}

/// What a file is (Setup bytes 10-11, session version 2).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[cfg_attr(
    feature = "serde",
    derive(serde::Serialize),
    serde(rename_all = "camelCase")
)]
pub enum FileType {
    /// 0x0001.
    CallStateUpdateVCard,
    /// 0x0002: Now Playing artwork (an image as the app provides it, e.g. JPEG).
    NowPlayingArtwork,
    /// 0x0003.
    NowPlayingPlaybackQueueContents,
    /// 0x0004.
    MediaLibraryUpdatePlaylistContents,
    /// 0x0006.
    MediaItemListNowPlayingPlaybackQueueContents,
    /// 0x0007.
    MediaItemListMediaLibraryUpdatePlaylistContents,
    /// 0x0008.
    AppDiscoveryIconData,
    /// A value no source names.
    Other(u16),
}

impl FileType {
    /// Wire value.
    pub const fn to_u16(self) -> u16 {
        match self {
            Self::CallStateUpdateVCard => 0x0001,
            Self::NowPlayingArtwork => 0x0002,
            Self::NowPlayingPlaybackQueueContents => 0x0003,
            Self::MediaLibraryUpdatePlaylistContents => 0x0004,
            Self::MediaItemListNowPlayingPlaybackQueueContents => 0x0006,
            Self::MediaItemListMediaLibraryUpdatePlaylistContents => 0x0007,
            Self::AppDiscoveryIconData => 0x0008,
            Self::Other(value) => value,
        }
    }

    /// Parses a wire value.
    pub const fn from_u16(value: u16) -> Self {
        match value {
            0x0001 => Self::CallStateUpdateVCard,
            0x0002 => Self::NowPlayingArtwork,
            0x0003 => Self::NowPlayingPlaybackQueueContents,
            0x0004 => Self::MediaLibraryUpdatePlaylistContents,
            0x0006 => Self::MediaItemListNowPlayingPlaybackQueueContents,
            0x0007 => Self::MediaItemListMediaLibraryUpdatePlaylistContents,
            0x0008 => Self::AppDiscoveryIconData,
            other => Self::Other(other),
        }
    }
}

/// A datagram shorter than its two header bytes, or a Setup without its file size.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[error("file transfer datagram too short ({0} bytes)")]
pub struct TruncatedDatagram(pub usize);

/// One file transfer datagram.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Datagram {
    /// Transfer identifier (matches e.g. the Now Playing artwork attribute).
    pub transfer_id: u8,
    /// Datagram type.
    pub kind: DatagramKind,
    /// Everything after the two header bytes.
    pub payload: Bytes,
}

impl Datagram {
    /// A datagram without payload (Start, Success, Failure, Cancel, Pause).
    pub fn control(transfer_id: u8, kind: DatagramKind) -> Self {
        Self {
            transfer_id,
            kind,
            payload: Bytes::new(),
        }
    }

    /// Serializes the datagram.
    pub fn encode(&self) -> Bytes {
        let mut out = BytesMut::with_capacity(DATAGRAM_HEADER_LEN + self.payload.len());
        out.put_u8(self.transfer_id);
        out.put_u8(self.kind.to_byte());
        out.put_slice(&self.payload);
        out.freeze()
    }

    /// Parses a datagram.
    pub fn decode(bytes: &[u8]) -> Result<Self, TruncatedDatagram> {
        match bytes {
            [transfer_id, kind, payload @ ..] => Ok(Self {
                transfer_id: *transfer_id,
                kind: DatagramKind::from_byte(*kind),
                payload: Bytes::copy_from_slice(payload),
            }),
            _ => Err(TruncatedDatagram(bytes.len())),
        }
    }
}

/// The payload of a Setup datagram.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Setup {
    /// File size in bytes.
    pub file_size: u64,
    /// File type; absent in a session version 1 Setup.
    pub file_type: Option<FileType>,
    /// Bytes after the file type, if any (meaning not established).
    pub setup_data: Bytes,
}

impl Setup {
    /// Parses a Setup payload (after the two header bytes).
    pub fn parse(payload: &[u8]) -> Result<Self, TruncatedDatagram> {
        let (size, rest) = payload
            .split_first_chunk::<SETUP_SIZE_LEN>()
            .ok_or(TruncatedDatagram(payload.len() + 2))?;
        let (file_type, setup_data) = match rest.split_first_chunk::<2>() {
            Some((file_type, data)) => (
                Some(FileType::from_u16(u16::from_be_bytes(*file_type))),
                Bytes::copy_from_slice(data),
            ),
            None => (None, Bytes::new()),
        };
        Ok(Self {
            file_size: u64::from_be_bytes(*size),
            file_type,
            setup_data,
        })
    }

    /// The Setup datagram for `transfer_id`.
    pub fn to_datagram(&self, transfer_id: u8) -> Datagram {
        let mut payload = BytesMut::with_capacity(SETUP_SIZE_LEN + 2 + self.setup_data.len());
        payload.put_u64(self.file_size);
        if let Some(file_type) = self.file_type {
            payload.put_u16(file_type.to_u16());
            payload.put_slice(&self.setup_data);
        }
        Datagram {
            transfer_id,
            kind: DatagramKind::Setup,
            payload: payload.freeze(),
        }
    }
}

/// Cuts `data` into data datagrams of at most `max_chunk` bytes of payload: FirstAndOnlyData
/// if it fits in one, else FirstData, Data..., LastData. An empty file is one empty
/// FirstAndOnlyData.
pub fn data_datagrams(transfer_id: u8, data: &Bytes, max_chunk: usize) -> Vec<Datagram> {
    let max_chunk = max_chunk.max(1);
    if data.len() <= max_chunk {
        return vec![Datagram {
            transfer_id,
            kind: DatagramKind::FirstAndOnlyData,
            payload: data.clone(),
        }];
    }
    let count = data.len().div_ceil(max_chunk);
    (0..count)
        .map(|index| {
            let start = index * max_chunk;
            let end = (start + max_chunk).min(data.len());
            let kind = match index {
                0 => DatagramKind::FirstData,
                last if last + 1 == count => DatagramKind::LastData,
                _ => DatagramKind::Data,
            };
            Datagram {
                transfer_id,
                kind,
                payload: data.slice(start..end),
            }
        })
        .collect()
}

/// Why the receiver gave up on a transfer (it answered Failure).
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[cfg_attr(
    feature = "serde",
    derive(serde::Serialize),
    serde(rename_all = "camelCase")
)]
pub enum TransferFailure {
    /// The Setup lacked the file size.
    #[error("setup datagram without a file size")]
    MalformedSetup,
    /// The announced or received size exceeds the receiver's limit.
    #[error("file larger than the {limit}-byte limit")]
    TooLarge {
        /// The limit.
        limit: u64,
    },
    /// A data datagram arrived out of order (FirstData twice, Data before FirstData).
    #[error("{0:?} datagram out of order")]
    OutOfOrder(DatagramKind),
    /// More or fewer bytes arrived than the Setup announced.
    #[error("received {received} bytes, setup announced {declared}")]
    SizeMismatch {
        /// Size from the Setup.
        declared: u64,
        /// Bytes received.
        received: u64,
    },
}

/// What a datagram changed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TransferEvent {
    /// A file arrived whole (Success was answered).
    Completed {
        /// Transfer identifier.
        transfer_id: u8,
        /// File type from the Setup, if it carried one.
        file_type: Option<FileType>,
        /// The file.
        data: Bytes,
    },
    /// The receiver answered Failure.
    Failed {
        /// Transfer identifier.
        transfer_id: u8,
        /// Why.
        reason: TransferFailure,
    },
    /// The sender cancelled a transfer in progress.
    Cancelled {
        /// Transfer identifier.
        transfer_id: u8,
    },
}

/// The result of [`Receiver::handle`]: a datagram to send back and/or an event.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Outcome {
    /// Send this on the file transfer session.
    pub reply: Option<Datagram>,
    /// Report this.
    pub event: Option<TransferEvent>,
}

#[derive(Debug)]
struct Transfer {
    id: u8,
    file_type: Option<FileType>,
    declared: u64,
    data: BytesMut,
    receiving: bool,
}

/// Receives files on one file transfer session. See the module docs.
#[derive(Debug)]
pub struct Receiver {
    transfers: VecDeque<Transfer>,
    max_file_size: u64,
}

impl Default for Receiver {
    fn default() -> Self {
        Self::new()
    }
}

impl Receiver {
    /// A receiver accepting files up to [`DEFAULT_MAX_FILE_SIZE`].
    pub fn new() -> Self {
        Self::with_max_file_size(DEFAULT_MAX_FILE_SIZE)
    }

    /// A receiver accepting files up to `max_file_size` bytes.
    pub fn with_max_file_size(max_file_size: u64) -> Self {
        Self {
            transfers: VecDeque::new(),
            max_file_size,
        }
    }

    /// Transfers set up and not finished.
    pub fn in_progress(&self) -> usize {
        self.transfers.len()
    }

    /// Forgets every transfer (for example after a link reset).
    pub fn clear(&mut self) {
        self.transfers.clear();
    }

    /// Handles one datagram from the sender.
    pub fn handle(&mut self, bytes: &[u8]) -> Outcome {
        let datagram = match Datagram::decode(bytes) {
            Ok(datagram) => datagram,
            Err(err) => {
                debug!(%err, "ignoring file transfer datagram");
                return Outcome::default();
            }
        };
        let id = datagram.transfer_id;
        match datagram.kind {
            DatagramKind::Setup => self.setup(id, &datagram.payload),
            DatagramKind::FirstData => self.data(id, &datagram.payload, true, false),
            DatagramKind::FirstAndOnlyData => self.data(id, &datagram.payload, true, true),
            DatagramKind::Data => self.data(id, &datagram.payload, false, false),
            DatagramKind::LastData => self.data(id, &datagram.payload, false, true),
            DatagramKind::Cancel => {
                if self.take(id).is_some() {
                    debug!(transfer_id = id, "file transfer cancelled by the sender");
                    Outcome {
                        reply: None,
                        event: Some(TransferEvent::Cancelled { transfer_id: id }),
                    }
                } else {
                    Outcome::default()
                }
            }
            kind @ (DatagramKind::Pause
            | DatagramKind::Start
            | DatagramKind::Success
            | DatagramKind::Failure
            | DatagramKind::Other(_)) => {
                debug!(transfer_id = id, ?kind, "ignoring file transfer datagram");
                Outcome::default()
            }
        }
    }

    fn setup(&mut self, id: u8, payload: &[u8]) -> Outcome {
        if self.take(id).is_some() {
            debug!(
                transfer_id = id,
                "file transfer set up again; restarting it"
            );
        }
        let Ok(setup) = Setup::parse(payload) else {
            return Self::fail(id, TransferFailure::MalformedSetup);
        };
        if setup.file_size > self.max_file_size {
            return Self::fail(
                id,
                TransferFailure::TooLarge {
                    limit: self.max_file_size,
                },
            );
        }
        if self.transfers.len() >= MAX_CONCURRENT_TRANSFERS
            && let Some(dropped) = self.transfers.pop_front()
        {
            debug!(transfer_id = dropped.id, "dropping a stalled file transfer");
        }
        let capacity = usize::try_from(setup.file_size)
            .unwrap_or(usize::MAX)
            .min(MAX_PREALLOCATION);
        debug!(
            transfer_id = id,
            size = setup.file_size,
            file_type = ?setup.file_type,
            "file transfer set up"
        );
        self.transfers.push_back(Transfer {
            id,
            file_type: setup.file_type,
            declared: setup.file_size,
            data: BytesMut::with_capacity(capacity),
            receiving: false,
        });
        Outcome {
            reply: Some(Datagram::control(id, DatagramKind::Start)),
            event: None,
        }
    }

    fn data(&mut self, id: u8, payload: &[u8], first: bool, last: bool) -> Outcome {
        let kind = match (first, last) {
            (true, true) => DatagramKind::FirstAndOnlyData,
            (true, false) => DatagramKind::FirstData,
            (false, true) => DatagramKind::LastData,
            (false, false) => DatagramKind::Data,
        };
        let max_file_size = self.max_file_size;
        let Some(transfer) = self.transfers.iter_mut().find(|t| t.id == id) else {
            debug!(transfer_id = id, ?kind, "data for a transfer not set up");
            return Outcome::default();
        };
        if transfer.receiving == first {
            self.take(id);
            return Self::fail(id, TransferFailure::OutOfOrder(kind));
        }
        transfer.receiving = true;
        transfer.data.extend_from_slice(payload);
        let received = transfer.data.len() as u64;
        let declared = transfer.declared;
        if received > max_file_size {
            self.take(id);
            return Self::fail(
                id,
                TransferFailure::TooLarge {
                    limit: max_file_size,
                },
            );
        }
        // A declared size of 0 is taken as "unknown".
        if declared > 0 && (received > declared || (last && received != declared)) {
            self.take(id);
            return Self::fail(id, TransferFailure::SizeMismatch { declared, received });
        }
        if !last {
            return Outcome::default();
        }
        let Some(done) = self.take(id) else {
            return Outcome::default();
        };
        debug!(transfer_id = id, bytes = received, "file transfer complete");
        Outcome {
            reply: Some(Datagram::control(id, DatagramKind::Success)),
            event: Some(TransferEvent::Completed {
                transfer_id: id,
                file_type: done.file_type,
                data: done.data.freeze(),
            }),
        }
    }

    fn take(&mut self, id: u8) -> Option<Transfer> {
        let index = self.transfers.iter().position(|t| t.id == id)?;
        self.transfers.remove(index)
    }

    fn fail(id: u8, reason: TransferFailure) -> Outcome {
        debug!(transfer_id = id, %reason, "file transfer failed");
        Outcome {
            reply: Some(Datagram::control(id, DatagramKind::Failure)),
            event: Some(TransferEvent::Failed {
                transfer_id: id,
                reason,
            }),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn setup(id: u8, size: u64) -> Vec<u8> {
        Setup {
            file_size: size,
            file_type: Some(FileType::NowPlayingArtwork),
            setup_data: Bytes::new(),
        }
        .to_datagram(id)
        .encode()
        .to_vec()
    }

    fn reply(outcome: &Outcome) -> Option<Vec<u8>> {
        outcome.reply.as_ref().map(|d| d.encode().to_vec())
    }

    #[test]
    fn setup_bytes() {
        // Setup for transfer 0x85: 186918 bytes of artwork (file type 2).
        assert_eq!(
            setup(0x85, 186_918),
            hex::decode("8504000000000002da260002").unwrap()
        );
        assert_eq!(
            Setup::parse(&hex::decode("000000000002da260002").unwrap()),
            Ok(Setup {
                file_size: 186_918,
                file_type: Some(FileType::NowPlayingArtwork),
                setup_data: Bytes::new(),
            })
        );
        // Version 1: no file type.
        assert_eq!(
            Setup::parse(&[0, 0, 0, 0, 0, 0, 0, 9]).map(|s| s.file_type),
            Ok(None)
        );
        assert!(Setup::parse(&[0, 0, 0]).is_err());
        assert!(Datagram::decode(&[7]).is_err());
    }

    #[test]
    fn multi_datagram_transfer_reassembles_in_order() {
        let file = Bytes::from((0..=255u8).cycle().take(1000).collect::<Vec<_>>());
        let mut receiver = Receiver::new();
        let start = receiver.handle(&setup(0x85, 1000));
        assert_eq!(reply(&start), Some(vec![0x85, 0x01]));
        assert_eq!(start.event, None);
        let pieces = data_datagrams(0x85, &file, 300);
        assert_eq!(
            pieces.iter().map(|d| d.kind).collect::<Vec<_>>(),
            [
                DatagramKind::FirstData,
                DatagramKind::Data,
                DatagramKind::Data,
                DatagramKind::LastData
            ]
        );
        assert_eq!(pieces[0].encode()[..2], [0x85, 0x80]);
        let (last, rest) = pieces.split_last().unwrap();
        for piece in rest {
            assert_eq!(receiver.handle(&piece.encode()), Outcome::default());
        }
        let done = receiver.handle(&last.encode());
        assert_eq!(reply(&done), Some(vec![0x85, 0x05]));
        assert_eq!(
            done.event,
            Some(TransferEvent::Completed {
                transfer_id: 0x85,
                file_type: Some(FileType::NowPlayingArtwork),
                data: file,
            })
        );
        assert_eq!(receiver.in_progress(), 0);
    }

    #[test]
    fn single_datagram_transfer() {
        let mut receiver = Receiver::new();
        receiver.handle(&setup(3, 2));
        let done = receiver.handle(&[3, 0xC0, 0xAA, 0xBB]);
        assert_eq!(reply(&done), Some(vec![3, 0x05]));
        assert!(matches!(
            done.event,
            Some(TransferEvent::Completed { transfer_id: 3, ref data, .. }) if data.as_ref() == [0xAA, 0xBB]
        ));
    }

    #[test]
    fn size_mismatch_and_order_errors_answer_failure() {
        let mut receiver = Receiver::new();
        receiver.handle(&setup(1, 4));
        let short = receiver.handle(&[1, 0xC0, 1, 2, 3]);
        assert_eq!(reply(&short), Some(vec![1, 0x06]));
        assert_eq!(
            short.event,
            Some(TransferEvent::Failed {
                transfer_id: 1,
                reason: TransferFailure::SizeMismatch {
                    declared: 4,
                    received: 3
                }
            })
        );
        receiver.handle(&setup(2, 4));
        let early = receiver.handle(&[2, 0x00, 1]);
        assert_eq!(reply(&early), Some(vec![2, 0x06]));
        assert!(matches!(
            early.event,
            Some(TransferEvent::Failed {
                reason: TransferFailure::OutOfOrder(DatagramKind::Data),
                ..
            })
        ));
        receiver.handle(&setup(4, 10));
        receiver.handle(&[4, 0x80, 1]);
        let twice = receiver.handle(&[4, 0x80, 1]);
        assert_eq!(reply(&twice), Some(vec![4, 0x06]));
        assert_eq!(receiver.in_progress(), 0);
        // Data for a transfer never set up is ignored without an answer.
        assert_eq!(receiver.handle(&[9, 0x40, 1]), Outcome::default());
    }

    #[test]
    fn oversized_and_malformed_setups_are_refused() {
        let mut receiver = Receiver::with_max_file_size(10);
        let big = receiver.handle(&setup(5, 11));
        assert_eq!(reply(&big), Some(vec![5, 0x06]));
        assert_eq!(
            big.event,
            Some(TransferEvent::Failed {
                transfer_id: 5,
                reason: TransferFailure::TooLarge { limit: 10 }
            })
        );
        let malformed = receiver.handle(&[6, 0x04, 0, 0]);
        assert_eq!(reply(&malformed), Some(vec![6, 0x06]));
        // Unknown size (0): bounded by the limit only.
        receiver.handle(&setup(7, 0));
        receiver.handle(&[7, 0x80, 1, 2, 3, 4, 5, 6]);
        let over = receiver.handle(&[7, 0x40, 7, 8, 9, 10, 11]);
        assert_eq!(reply(&over), Some(vec![7, 0x06]));
    }

    #[test]
    fn cancel_drops_the_transfer() {
        let mut receiver = Receiver::new();
        receiver.handle(&setup(8, 4));
        receiver.handle(&[8, 0x80, 1, 2]);
        let cancelled = receiver.handle(&[8, 0x02]);
        assert_eq!(cancelled.reply, None);
        assert_eq!(
            cancelled.event,
            Some(TransferEvent::Cancelled { transfer_id: 8 })
        );
        assert_eq!(receiver.handle(&[8, 0x40, 3, 4]), Outcome::default());
        assert_eq!(receiver.handle(&[8, 0x02]), Outcome::default());
        // Pause and stray replies change nothing.
        receiver.handle(&setup(9, 1));
        assert_eq!(receiver.handle(&[9, 0x03]), Outcome::default());
        assert_eq!(receiver.handle(&[9, 0x05]), Outcome::default());
        assert_eq!(receiver.in_progress(), 1);
    }

    #[test]
    fn interleaved_transfers_and_restarts() {
        let mut receiver = Receiver::new();
        receiver.handle(&setup(1, 2));
        receiver.handle(&setup(2, 2));
        receiver.handle(&[1, 0x80, 0x11]);
        receiver.handle(&[2, 0x80, 0x21]);
        let two = receiver.handle(&[2, 0x40, 0x22]);
        assert!(matches!(
            two.event,
            Some(TransferEvent::Completed { transfer_id: 2, ref data, .. }) if data.as_ref() == [0x21, 0x22]
        ));
        // A new Setup for transfer 1 restarts it.
        receiver.handle(&setup(1, 1));
        let one = receiver.handle(&[1, 0xC0, 0x99]);
        assert!(matches!(
            one.event,
            Some(TransferEvent::Completed { transfer_id: 1, ref data, .. }) if data.as_ref() == [0x99]
        ));
        for id in 0..20u8 {
            receiver.handle(&setup(id, 1));
        }
        assert_eq!(receiver.in_progress(), MAX_CONCURRENT_TRANSFERS);
    }

    #[test]
    fn kinds_round_trip() {
        for value in 0..=u8::MAX {
            assert_eq!(DatagramKind::from_byte(value).to_byte(), value);
        }
        for value in [0u16, 1, 2, 3, 4, 5, 6, 7, 8, 0xFFFF] {
            assert_eq!(FileType::from_u16(value).to_u16(), value);
        }
        assert_eq!(
            data_datagrams(1, &Bytes::new(), 10)[0].kind,
            DatagramKind::FirstAndOnlyData
        );
    }
}
