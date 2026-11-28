//! The control session as a byte stream.
//!
//! A control message can be longer than one link packet's payload, and one packet can carry
//! several messages. [`Reassembler`] rebuilds messages from session payloads using the
//! `40 40` start bytes and the length field; [`split_for_link`] cuts an encoded message
//! into payloads no larger than the link's limit.

use bytes::{Buf, Bytes, BytesMut};

use super::{MESSAGE_HEADER_LEN, Message, MessageError, START_OF_MESSAGE};

/// Rebuilds control messages from the payloads of one session, in order.
///
/// Bytes that cannot start a message are skipped (and counted) until the next `40 40`.
/// A framed message whose parameters do not parse is consumed and reported as an error, so
/// one bad message does not block the ones after it.
#[derive(Debug, Default)]
pub struct Reassembler {
    buffer: BytesMut,
    skipped_bytes: u64,
}

impl Reassembler {
    /// Creates an empty reassembler.
    pub fn new() -> Self {
        Self::default()
    }

    /// Appends one session payload.
    pub fn push(&mut self, payload: &[u8]) {
        self.buffer.extend_from_slice(payload);
    }

    /// Returns the next complete message, `Some(Err(_))` for a framed message that does not
    /// parse, or `None` when more bytes are needed.
    pub fn next_message(&mut self) -> Option<Result<Message, MessageError>> {
        loop {
            self.skip_to_start();
            if self.buffer.len() < MESSAGE_HEADER_LEN {
                return None;
            }
            let len = usize::from(u16::from_be_bytes([self.buffer[2], self.buffer[3]]));
            if len < MESSAGE_HEADER_LEN {
                // Not a real header: resynchronize one byte later.
                self.skip(1);
                continue;
            }
            if self.buffer.len() < len {
                return None;
            }
            let raw = self.buffer.split_to(len);
            return Some(Message::decode(&raw));
        }
    }

    /// Bytes discarded while looking for a message start.
    pub fn skipped_bytes(&self) -> u64 {
        self.skipped_bytes
    }

    /// Bytes held while waiting for the rest of a message.
    pub fn buffered_len(&self) -> usize {
        self.buffer.len()
    }

    /// Drops any partial message (for example after a link reset).
    pub fn clear(&mut self) {
        self.buffer.clear();
    }

    /// Discards bytes until the buffer starts with `40 40` (or a lone trailing `40`).
    fn skip_to_start(&mut self) {
        let start = self
            .buffer
            .windows(2)
            .position(|pair| pair == START_OF_MESSAGE);
        match start {
            Some(0) => {}
            Some(n) => self.skip(n),
            None => {
                // Keep a trailing 0x40: it may be the first half of a start marker.
                let keep = usize::from(self.buffer.last() == Some(&START_OF_MESSAGE[0]));
                self.skip(self.buffer.len() - keep);
            }
        }
    }

    fn skip(&mut self, n: usize) {
        self.buffer.advance(n);
        self.skipped_bytes += n as u64;
    }
}

/// Splits an encoded message into link payloads of at most `max_payload` bytes (at least
/// one byte each). The pieces share the message's buffer.
pub fn split_for_link(mut message: Bytes, max_payload: usize) -> impl Iterator<Item = Bytes> {
    let max = max_payload.max(1);
    std::iter::from_fn(move || {
        if message.is_empty() {
            None
        } else {
            Some(message.split_to(max.min(message.len())))
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::control::Param;

    fn message(id: u16, blob_len: usize) -> Message {
        let data: Vec<u8> = (0..blob_len)
            .map(|i| u8::try_from(i % 251).unwrap())
            .collect();
        Message::new(id, vec![Param::blob(0, data)])
    }

    fn drain(reassembler: &mut Reassembler) -> Vec<Result<Message, MessageError>> {
        std::iter::from_fn(|| reassembler.next_message()).collect()
    }

    #[test]
    fn reassembles_a_message_spanning_packets() {
        let original = message(0xAA01, 600);
        let bytes = original.encode().unwrap();
        let pieces: Vec<Bytes> = split_for_link(bytes.clone(), 250).collect();
        assert_eq!(
            pieces.iter().map(Bytes::len).collect::<Vec<_>>(),
            [250, 250, 110]
        );
        assert_eq!(pieces.concat(), bytes.to_vec());
        let mut reassembler = Reassembler::new();
        reassembler.push(&pieces[0]);
        reassembler.push(&pieces[1]);
        assert!(reassembler.next_message().is_none(), "incomplete");
        assert_eq!(reassembler.buffered_len(), 500);
        reassembler.push(&pieces[2]);
        assert_eq!(drain(&mut reassembler), vec![Ok(original)]);
        assert_eq!(reassembler.buffered_len(), 0);
    }

    #[test]
    fn the_largest_message_crosses_the_largest_payloads() {
        let largest = message(0x1D01, 65_525);
        let bytes = largest.encode().unwrap();
        assert_eq!(bytes.len(), usize::from(u16::MAX));
        let pieces: Vec<Bytes> = split_for_link(bytes, crate::link::MAX_PAYLOAD_LEN).collect();
        assert_eq!(
            pieces.iter().map(Bytes::len).collect::<Vec<_>>(),
            [65_525, 10]
        );
        let mut reassembler = Reassembler::new();
        reassembler.push(&pieces[0]);
        assert!(reassembler.next_message().is_none());
        reassembler.push(&pieces[1]);
        assert_eq!(drain(&mut reassembler), vec![Ok(largest)]);
    }

    #[test]
    fn splits_several_messages_out_of_one_packet() {
        let a = Message::new(0x1D02, vec![]);
        let b = Message::new(0x4E0D, vec![Param::u8(0, 1)]);
        let c = message(0x5703, 20);
        let mut payload = a.encode().unwrap().to_vec();
        payload.extend_from_slice(&b.encode().unwrap());
        let c_bytes = c.encode().unwrap();
        payload.extend_from_slice(&c_bytes[..10]);
        let mut reassembler = Reassembler::new();
        reassembler.push(&payload);
        assert_eq!(drain(&mut reassembler), vec![Ok(a), Ok(b)]);
        reassembler.push(&c_bytes[10..]);
        assert_eq!(drain(&mut reassembler), vec![Ok(c)]);
    }

    #[test]
    fn reassembles_byte_at_a_time() {
        let messages = [message(0x1D01, 300), Message::new(0xAA00, vec![])];
        let stream: Vec<u8> = messages
            .iter()
            .flat_map(|m| m.encode().unwrap().to_vec())
            .collect();
        let mut reassembler = Reassembler::new();
        let mut out = Vec::new();
        for byte in stream {
            reassembler.push(&[byte]);
            out.extend(drain(&mut reassembler));
        }
        assert_eq!(out, messages.map(Ok).to_vec());
        assert_eq!(reassembler.skipped_bytes(), 0);
    }

    #[test]
    fn skips_noise_and_reports_bad_messages() {
        let good = Message::new(0x1D00, vec![]);
        let mut stream = vec![0x00, 0x13, 0x41];
        // Framed correctly, but the parameter length runs past the message.
        stream.extend_from_slice(&[0x40, 0x40, 0x00, 0x0A, 0x12, 0x34, 0x00, 0x09, 0x00, 0x00]);
        // A start marker with an impossible length.
        stream.extend_from_slice(&[0x40, 0x40, 0x00, 0x02]);
        stream.extend_from_slice(&good.encode().unwrap());
        let mut reassembler = Reassembler::new();
        reassembler.push(&stream);
        let out = drain(&mut reassembler);
        assert_eq!(out.len(), 2, "{out:?}");
        assert!(matches!(out[0], Err(MessageError::LengthMismatch { .. })));
        assert_eq!(out[1], Ok(good));
        assert!(reassembler.skipped_bytes() >= 3);
    }

    #[test]
    fn keeps_a_split_start_marker() {
        let good = Message::new(0x1D00, vec![]).encode().unwrap();
        let mut reassembler = Reassembler::new();
        reassembler.push(&[0x99, good[0]]);
        assert!(reassembler.next_message().is_none());
        reassembler.push(&good[1..]);
        assert_eq!(
            drain(&mut reassembler),
            vec![Ok(Message::new(0x1D00, vec![]))]
        );
        assert_eq!(reassembler.skipped_bytes(), 1);
    }

    #[test]
    fn split_never_yields_empty_pieces() {
        let bytes = Bytes::from_static(&[1, 2, 3]);
        assert_eq!(split_for_link(bytes.clone(), 0).count(), 3);
        assert_eq!(
            split_for_link(bytes.clone(), 10).collect::<Vec<_>>(),
            vec![bytes]
        );
        assert_eq!(split_for_link(Bytes::new(), 10).count(), 0);
    }
}
