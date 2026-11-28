//! iAP2 link-layer packet framing.
//!
//! ```text
//! +------+------+---------+---------+---------+-----+-----+---------+----------+---------+--------+
//! | 0xFF | 0x5A | len(hi) | len(lo) | control | seq | ack | session | hdr csum | payload | p csum |
//! +------+------+---------+---------+---------+-----+-----+---------+----------+---------+--------+
//! ```
//!
//! `len` covers the whole packet: the 9-byte header plus, when a payload is present, the
//! payload and its 1-byte checksum. Both checksums are the two's complement of the 8-bit sum
//! of the bytes they cover, so the covered bytes plus the checksum sum to zero.

use bytes::{Buf, BufMut, Bytes, BytesMut};

/// First two bytes of every link packet.
pub const START_OF_PACKET: [u8; 2] = [0xFF, 0x5A];
/// Size of the fixed packet header, including its checksum.
pub const HEADER_LEN: usize = 9;
/// The byte sequence each side sends to announce iAP2 support before link sync.
pub const DETECT_SEQUENCE: [u8; 6] = [0xFF, 0x55, 0x02, 0x00, 0xEE, 0x10];
/// Largest packet the 16-bit length field can describe.
pub const MAX_PACKET_LEN: usize = u16::MAX as usize;
/// Largest payload that fits in a maximum-length packet.
pub const MAX_PAYLOAD_LEN: usize = MAX_PACKET_LEN - HEADER_LEN - 1;

/// Control-byte flags.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub struct Control(u8);

impl Control {
    /// Synchronization: carries link parameters during link setup.
    pub const SYN: Self = Self(0x80);
    /// The `ack` field is valid.
    pub const ACK: Self = Self(0x40);
    /// Extended acknowledgement: the payload lists sequence numbers, one byte each. Sources
    /// disagree whether they are missing or were received out of order; [`super::Link`]
    /// takes them as missing and resends everything outstanding.
    pub const EAK: Self = Self(0x20);
    /// Link reset.
    pub const RST: Self = Self(0x10);
    /// The sender is going to sleep.
    pub const SLP: Self = Self(0x08);

    /// The empty set.
    pub const fn empty() -> Self {
        Self(0)
    }

    /// Raw control byte.
    pub const fn bits(self) -> u8 {
        self.0
    }

    /// Builds from a raw byte, keeping reserved bits so they round-trip.
    pub const fn from_bits(bits: u8) -> Self {
        Self(bits)
    }

    /// True if every flag in `other` is set.
    pub const fn contains(self, other: Self) -> bool {
        self.0 & other.0 == other.0
    }
}

impl std::ops::BitOr for Control {
    type Output = Self;
    fn bitor(self, rhs: Self) -> Self {
        Self(self.0 | rhs.0)
    }
}

/// A decoded link packet.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Packet {
    /// Control flags.
    pub control: Control,
    /// Packet sequence number.
    pub seq: u8,
    /// Acknowledged sequence number (valid when `ACK` is set).
    pub ack: u8,
    /// Session the payload belongs to; zero for link-control packets.
    pub session_id: u8,
    /// Payload, possibly empty.
    pub payload: Bytes,
}

/// Errors encoding a packet.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum EncodeError {
    /// The payload does not fit in the 16-bit length field.
    #[error("payload of {0} bytes exceeds the maximum of {MAX_PAYLOAD_LEN}")]
    PayloadTooLarge(usize),
}

/// Computes the iAP2 checksum of `bytes`: the value that makes the 8-bit sum zero.
pub fn checksum(bytes: &[u8]) -> u8 {
    bytes
        .iter()
        .fold(0u8, |sum, &b| sum.wrapping_add(b))
        .wrapping_neg()
}

impl Packet {
    /// Total encoded length.
    pub fn encoded_len(&self) -> usize {
        if self.payload.is_empty() {
            HEADER_LEN
        } else {
            HEADER_LEN + self.payload.len() + 1
        }
    }

    /// Serializes the packet.
    pub fn encode(&self) -> Result<Bytes, EncodeError> {
        if self.payload.len() > MAX_PAYLOAD_LEN {
            return Err(EncodeError::PayloadTooLarge(self.payload.len()));
        }
        let len = self.encoded_len();
        let mut out = BytesMut::with_capacity(len);
        out.put_slice(&START_OF_PACKET);
        // Checked above: len <= MAX_PACKET_LEN.
        out.put_u16(u16::try_from(len).map_err(|_| EncodeError::PayloadTooLarge(len))?);
        out.put_u8(self.control.bits());
        out.put_u8(self.seq);
        out.put_u8(self.ack);
        out.put_u8(self.session_id);
        let header_checksum = checksum(&out);
        out.put_u8(header_checksum);
        if !self.payload.is_empty() {
            out.put_slice(&self.payload);
            out.put_u8(checksum(&self.payload));
        }
        Ok(out.freeze())
    }
}

/// Something the decoder found in the byte stream.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Frame {
    /// A valid link packet.
    Packet(Packet),
    /// The iAP2 detect sequence ([`DETECT_SEQUENCE`]).
    Detect,
}

/// Streaming decoder that tolerates noise and corrupt packets.
///
/// Bytes that cannot start a frame are skipped. A packet whose header checksum fails is
/// treated as noise (the decoder resynchronizes one byte later). A packet whose payload
/// checksum fails is dropped whole and counted in [`Decoder::corrupt_packets`]; the peer's
/// retransmission recovers it.
#[derive(Debug, Default)]
pub struct Decoder {
    buffer: BytesMut,
    corrupt_packets: u64,
    skipped_bytes: u64,
}

impl Decoder {
    /// Creates an empty decoder.
    pub fn new() -> Self {
        Self::default()
    }

    /// Appends received bytes.
    pub fn extend(&mut self, data: &[u8]) {
        self.buffer.extend_from_slice(data);
    }

    /// Number of packets dropped because of a payload checksum mismatch.
    pub fn corrupt_packets(&self) -> u64 {
        self.corrupt_packets
    }

    /// Number of bytes discarded while searching for a frame start.
    pub fn skipped_bytes(&self) -> u64 {
        self.skipped_bytes
    }

    /// Returns the next complete frame, or `None` if more bytes are needed.
    pub fn next_frame(&mut self) -> Option<Frame> {
        loop {
            // Find a plausible frame start.
            let start = self.buffer.iter().position(|&b| b == 0xFF);
            match start {
                None => {
                    self.skip(self.buffer.len());
                    return None;
                }
                Some(n) => self.skip(n),
            }
            if self.buffer.len() < 2 {
                return None;
            }
            match self.buffer[1] {
                0x55 => {
                    if self.buffer.len() < DETECT_SEQUENCE.len() {
                        return None;
                    }
                    if self.buffer[..DETECT_SEQUENCE.len()] == DETECT_SEQUENCE {
                        self.buffer.advance(DETECT_SEQUENCE.len());
                        return Some(Frame::Detect);
                    }
                    self.skip(1);
                }
                0x5A => {
                    if self.buffer.len() < HEADER_LEN {
                        return None;
                    }
                    if checksum(&self.buffer[..HEADER_LEN]) != 0 {
                        self.skip(1);
                        continue;
                    }
                    let len = usize::from(u16::from_be_bytes([self.buffer[2], self.buffer[3]]));
                    // A payload needs at least one byte plus its checksum.
                    if len != HEADER_LEN && len < HEADER_LEN + 2 {
                        self.skip(1);
                        continue;
                    }
                    if self.buffer.len() < len {
                        return None;
                    }
                    let mut raw = self.buffer.split_to(len).freeze();
                    let header = raw.split_to(HEADER_LEN);
                    let payload = if len == HEADER_LEN {
                        Bytes::new()
                    } else if checksum(&raw) == 0 {
                        raw.slice(..raw.len() - 1)
                    } else {
                        self.corrupt_packets += 1;
                        continue;
                    };
                    return Some(Frame::Packet(Packet {
                        control: Control::from_bits(header[4]),
                        seq: header[5],
                        ack: header[6],
                        session_id: header[7],
                        payload,
                    }));
                }
                _ => self.skip(1),
            }
        }
    }

    fn skip(&mut self, n: usize) {
        self.buffer.advance(n);
        self.skipped_bytes += n as u64;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn packet(control: Control, seq: u8, ack: u8, session_id: u8, payload: &[u8]) -> Packet {
        Packet {
            control,
            seq,
            ack,
            session_id,
            payload: Bytes::copy_from_slice(payload),
        }
    }

    #[test]
    fn checksum_makes_sum_zero() {
        let data = [0xFF, 0x5A, 0x00, 0x09, 0x40, 0x2B, 0x10, 0x00];
        let c = checksum(&data);
        let total = data.iter().fold(c, |s, &b| s.wrapping_add(b));
        assert_eq!(total, 0);
        assert_eq!(checksum(&[]), 0);
    }

    #[test]
    fn encodes_ack_only_packet() {
        let bytes = packet(Control::ACK, 0x2B, 0x10, 0, &[]).encode().unwrap();
        // FF+5A+00+09+40+2B+10+00 = 0x1DD -> 0xDD; checksum = 0x100 - 0xDD = 0x23.
        assert_eq!(
            bytes.as_ref(),
            [0xFF, 0x5A, 0x00, 0x09, 0x40, 0x2B, 0x10, 0x00, 0x23]
        );
    }

    #[test]
    fn encodes_payload_with_checksum() {
        let bytes = packet(
            Control::ACK,
            1,
            2,
            10,
            &[0x40, 0x40, 0x00, 0x06, 0xAA, 0x00],
        )
        .encode()
        .unwrap();
        assert_eq!(bytes.len(), HEADER_LEN + 6 + 1);
        assert_eq!(&bytes[2..4], &[0x00, 0x10]);
        assert_eq!(checksum(&bytes[..HEADER_LEN]), 0);
        assert_eq!(checksum(&bytes[HEADER_LEN..]), 0);
    }

    #[test]
    fn round_trips_through_decoder() {
        let original = packet(Control::SYN | Control::ACK, 0x7F, 0x80, 0, b"hello");
        let mut decoder = Decoder::new();
        decoder.extend(&original.encode().unwrap());
        assert_eq!(decoder.next_frame(), Some(Frame::Packet(original)));
        assert_eq!(decoder.next_frame(), None);
    }

    #[test]
    fn decodes_byte_at_a_time_with_noise() {
        let a = packet(Control::ACK, 1, 0, 10, b"first");
        let b = packet(Control::ACK, 2, 0, 10, b"second");
        let mut stream = vec![0x00, 0xFF, 0x13, 0x37];
        stream.extend_from_slice(&DETECT_SEQUENCE);
        stream.extend_from_slice(&a.encode().unwrap());
        stream.extend_from_slice(&[0xFF, 0x5A, 0x00]); // truncated garbage header
        stream.extend_from_slice(&b.encode().unwrap());

        let mut decoder = Decoder::new();
        let mut frames = Vec::new();
        for byte in stream {
            decoder.extend(&[byte]);
            while let Some(frame) = decoder.next_frame() {
                frames.push(frame);
            }
        }
        assert_eq!(
            frames,
            vec![Frame::Detect, Frame::Packet(a), Frame::Packet(b)]
        );
        assert!(decoder.skipped_bytes() >= 4);
    }

    #[test]
    fn drops_packet_with_bad_payload_checksum() {
        let good = packet(Control::ACK, 3, 0, 10, b"ok");
        let mut corrupt = packet(Control::ACK, 2, 0, 10, b"bad")
            .encode()
            .unwrap()
            .to_vec();
        let last = corrupt.len() - 2;
        corrupt[last] ^= 0x01;
        let mut decoder = Decoder::new();
        decoder.extend(&corrupt);
        decoder.extend(&good.encode().unwrap());
        assert_eq!(decoder.next_frame(), Some(Frame::Packet(good)));
        assert_eq!(decoder.corrupt_packets(), 1);
    }

    #[test]
    fn smallest_and_largest_payloads_round_trip() {
        let smallest = packet(Control::ACK, 1, 2, 10, &[0x00]);
        let bytes = smallest.encode().unwrap();
        assert_eq!(
            bytes.as_ref(),
            hex::decode("ff5a000b4001020a4f0000").unwrap()
        );
        let largest = packet(Control::ACK, 0xFF, 0x00, 10, &vec![0x5A; MAX_PAYLOAD_LEN]);
        let large_bytes = largest.encode().unwrap();
        assert_eq!(large_bytes.len(), MAX_PACKET_LEN);
        assert_eq!(large_bytes[..4], [0xFF, 0x5A, 0xFF, 0xFF]);
        let mut decoder = Decoder::new();
        decoder.extend(&large_bytes);
        decoder.extend(&bytes);
        assert_eq!(decoder.next_frame(), Some(Frame::Packet(largest)));
        assert_eq!(decoder.next_frame(), Some(Frame::Packet(smallest)));
        assert_eq!(decoder.next_frame(), None);
    }

    #[test]
    fn rejects_oversized_payload() {
        let big = Packet {
            control: Control::ACK,
            seq: 0,
            ack: 0,
            session_id: 10,
            payload: Bytes::from(vec![0u8; MAX_PAYLOAD_LEN + 1]),
        };
        assert_eq!(
            big.encode(),
            Err(EncodeError::PayloadTooLarge(MAX_PAYLOAD_LEN + 1))
        );
    }

    /// Decodes one captured frame, checks it re-encodes byte for byte, and returns it.
    fn captured(hex_frame: &str) -> Packet {
        let raw = hex::decode(hex_frame).unwrap();
        let mut decoder = Decoder::new();
        decoder.extend(&raw);
        let Some(Frame::Packet(packet)) = decoder.next_frame() else {
            panic!("captured frame did not decode: {hex_frame}");
        };
        assert_eq!(decoder.next_frame(), None);
        assert_eq!(packet.encode().unwrap().as_ref(), raw.as_slice());
        packet
    }

    #[test]
    fn decodes_captured_frames_byte_exact() {
        // Frames captured from real iAP2 links.
        let ivi_syn = captured("ff5a001a80e80000250140200003e800321e1401000202010149");
        assert_eq!(ivi_syn.control, Control::SYN);
        assert_eq!((ivi_syn.seq, ivi_syn.ack, ivi_syn.session_id), (0xE8, 0, 0));

        let device_syn_ack = captured("ff5a001ac01de800c8017fffff03e800321e140100020201012c");
        assert_eq!(device_syn_ack.control, Control::SYN | Control::ACK);
        // The SYN+ACK acknowledges the accessory's SYN PSN.
        assert_eq!(device_syn_ack.seq, 0x1D);
        assert_eq!(device_syn_ack.ack, ivi_syn.seq);

        let start_identification = captured("ff5a0010401ee80150404000061d005d");
        assert_eq!(start_identification.control, Control::ACK);
        // First data PSN is the SYN PSN + 1; the session is the control session (1).
        assert_eq!(start_identification.seq, device_syn_ack.seq.wrapping_add(1));
        assert_eq!(start_identification.session_id, 1);
        assert_eq!(
            start_identification.payload.as_ref(),
            [0x40, 0x40, 0x00, 0x06, 0x1D, 0x00]
        );

        let smartbox_syn = captured("ff5a001780240000ec01010080140b1017100301000222");
        assert_eq!(smartbox_syn.control, Control::SYN);
        assert_eq!(smartbox_syn.seq, 0x24);
    }

    #[test]
    fn captured_header_checksum_verifies() {
        // Header of a captured 0x1D01 packet.
        let header = hex::decode("ff5a010d40039b0ab1").unwrap();
        assert_eq!(checksum(&header), 0);
        assert_eq!(checksum(&header[..HEADER_LEN - 1]), header[HEADER_LEN - 1]);
        // Length 269, data packet on control session 10.
        assert_eq!(u16::from_be_bytes([header[2], header[3]]), 269);
        assert_eq!(header[4], Control::ACK.bits());
        assert_eq!(header[7], 10);
    }
}
