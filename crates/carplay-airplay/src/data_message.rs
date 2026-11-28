//! Messages on the iAP2 tunnel (data stream type 130), sans-IO.
//!
//! An iPhone on iOS 27 puts each iAP2 packet it sends in one message, inside the stream's
//! encrypted frames. The header is the one AirPlay data streams use:
//!
//! ```text
//!   0   u32 BE  message length, this header included
//!   4   [12]    type, ASCII, zero-padded: "sync" (request), "rply" (reply), "asyn"
//!   16  [4]     command: "comm", "cmnd", or zero in a reply
//!   20  u64 BE  sequence number (a "rply" echoes its "sync")
//!   28  u32     padding
//!   32  payload (here: one iAP2 packet, the link marker or a link frame)
//! ```
//!
//! A capture of an iPhone18,2 on iOS 27.2.1 had only `asyn` + `comm` messages with sequence
//! number zero, which expect no reply. The receiver never writes to this stream: its iAP2 goes to
//! the phone as `iAPSendMessage` commands. The stream may also carry bare iAP2 frames, so
//! [`Deframer`] accepts both: an iAP2 packet starts with `FF`, a message with the high byte
//! of its length, `00`.

use bytes::{Buf, Bytes, BytesMut};

/// Header length.
pub const HEADER_LEN: usize = 32;
/// Largest message accepted (an iAP2 link frame is at most 64 KiB).
const MAX_LEN: usize = 1 << 20;
/// First byte of every iAP2 packet (marker `FF 55`, frame `FF 5A`).
const IAP2_START: u8 = 0xFF;

/// How the phone sends on the tunnel.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Framing {
    /// One message per iAP2 packet (iOS 27).
    Messages,
    /// Bare iAP2 bytes.
    Bare,
}

/// One received message.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DataMessage {
    /// The type, without its zero padding (`asyn` for iAP2; empty for bare bytes).
    pub kind: String,
    /// The payload.
    pub payload: Bytes,
}

/// A message whose length is impossible; the stream cannot be read past it.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("data message length {0} is out of range")]
pub struct BadLength(pub usize);

/// Splits the phone's decrypted bytes into messages, whichever framing it uses.
#[derive(Debug, Default)]
pub struct Deframer {
    buffer: BytesMut,
    framing: Option<Framing>,
}

impl Deframer {
    /// A deframer that has seen nothing yet.
    pub fn new() -> Self {
        Self::default()
    }

    /// The phone's framing, once its first byte has arrived.
    pub fn framing(&self) -> Option<Framing> {
        self.framing
    }

    /// Adds received bytes and returns the messages they complete. Bare bytes come back as
    /// they arrived.
    pub fn push(&mut self, data: &[u8]) -> Result<Vec<DataMessage>, BadLength> {
        if data.is_empty() {
            return Ok(Vec::new());
        }
        let framing = *self.framing.get_or_insert(if data[0] == IAP2_START {
            Framing::Bare
        } else {
            Framing::Messages
        });
        if framing == Framing::Bare {
            return Ok(vec![DataMessage {
                kind: String::new(),
                payload: Bytes::copy_from_slice(data),
            }]);
        }
        self.buffer.extend_from_slice(data);
        let mut messages = Vec::new();
        while self.buffer.len() >= 4 {
            let len = u32::from_be_bytes([
                self.buffer[0],
                self.buffer[1],
                self.buffer[2],
                self.buffer[3],
            ]) as usize;
            if !(HEADER_LEN..=MAX_LEN).contains(&len) {
                return Err(BadLength(len));
            }
            if self.buffer.len() < len {
                break;
            }
            let mut message = self.buffer.split_to(len).freeze();
            let kind = message[4..16]
                .iter()
                .take_while(|b| **b != 0)
                .map(|b| char::from(*b))
                .collect();
            message.advance(HEADER_LEN);
            messages.push(DataMessage {
                kind,
                payload: message,
            });
        }
        Ok(messages)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn unhex(s: &str) -> Vec<u8> {
        (0..s.len())
            .step_by(2)
            .map(|i| u8::from_str_radix(&s[i..i + 2], 16).unwrap())
            .collect()
    }

    /// The phone's first two messages from the iOS 27.2.1 capture: the link marker, then its
    /// SYN+ACK.
    const MARKER: &str = "000000266173796e0000000000000000636f6d6d000000000000000000000000\
                          ff550200ee10";
    const SYN_ACK: &str = "0000003a6173796e0000000000000000636f6d6d000000000000000000000000\
                           ff5a001ac08539000f017fffff0000000000000a00020c010267";

    #[test]
    fn splits_the_phones_messages_however_they_arrive() {
        let stream = [unhex(MARKER), unhex(SYN_ACK)].concat();
        for cut in [1, 4, 31, 32, 37, 38, 39, stream.len() - 1] {
            let mut deframer = Deframer::new();
            let mut got = deframer.push(&stream[..cut]).unwrap();
            got.extend(deframer.push(&stream[cut..]).unwrap());
            assert_eq!(deframer.framing(), Some(Framing::Messages));
            let payloads: Vec<Vec<u8>> = got.iter().map(|m| m.payload.to_vec()).collect();
            assert_eq!(
                payloads,
                [unhex("ff550200ee10"), unhex(SYN_ACK)[HEADER_LEN..].to_vec()],
                "cut at {cut}"
            );
            assert!(got.iter().all(|m| m.kind == "asyn"));
        }
    }

    #[test]
    fn bare_iap2_passes_through() {
        let mut deframer = Deframer::new();
        let got = deframer.push(&unhex("ff550200ee10")).unwrap();
        assert_eq!(deframer.framing(), Some(Framing::Bare));
        assert_eq!(got[0].payload.as_ref(), unhex("ff550200ee10"));
        // Later bytes are bare too, whatever they start with.
        let got = deframer.push(&[0x00, 0x01]).unwrap();
        assert_eq!(got[0].payload.as_ref(), [0x00, 0x01]);
    }

    #[test]
    fn impossible_lengths_are_refused() {
        assert_eq!(Deframer::new().push(&[0, 0, 0, 5, 0]), Err(BadLength(5)));
        assert_eq!(
            Deframer::new().push(&[0, 0x20, 0, 0]),
            Err(BadLength(0x0020_0000))
        );
    }
}
