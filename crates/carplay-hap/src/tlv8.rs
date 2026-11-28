//! TLV8: the type-length-value encoding used by HomeKit pairing messages.
//!
//! Each item is `type(1) | length(1) | value(length)`. Values longer than 255 bytes are split
//! into consecutive items of the same type; a decoder joins consecutive same-type items back
//! together. Two distinct values of the same type that happen to be adjacent are kept apart
//! by a zero-length separator item (type `0xFF`).

use bytes::{BufMut, Bytes, BytesMut};

/// TLV item types used by pairing.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[repr(u8)]
pub enum TlvType {
    /// Pairing method.
    Method = 0x00,
    /// Pairing identifier.
    Identifier = 0x01,
    /// SRP salt.
    Salt = 0x02,
    /// Curve25519, Ed25519 or SRP public key.
    PublicKey = 0x03,
    /// SRP proof.
    Proof = 0x04,
    /// Encrypted data with the authentication tag appended.
    EncryptedData = 0x05,
    /// Pairing state (message number).
    State = 0x06,
    /// Error code.
    Error = 0x07,
    /// Seconds to wait before retrying.
    RetryDelay = 0x08,
    /// X.509 certificate (MFi).
    Certificate = 0x09,
    /// Ed25519 or MFi signature.
    Signature = 0x0A,
    /// Controller permissions.
    Permissions = 0x0B,
    /// Non-last fragment of a fragmented exchange.
    FragmentData = 0x0C,
    /// Last fragment of a fragmented exchange.
    FragmentLast = 0x0D,
    /// Pairing type flags.
    Flags = 0x13,
    /// Zero-length separator between list items.
    Separator = 0xFF,
}

/// Pairing error codes carried in a [`TlvType::Error`] item.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[repr(u8)]
pub enum TlvError {
    /// Generic error.
    Unknown = 0x01,
    /// Setup code or signature verification failed.
    Authentication = 0x02,
    /// The client must back off and retry later.
    Backoff = 0x03,
    /// No room for more pairings.
    MaxPeers = 0x04,
    /// Too many failed attempts.
    MaxTries = 0x05,
    /// Pairing method unavailable.
    Unavailable = 0x06,
    /// Already pairing with another client.
    Busy = 0x07,
}

/// Malformed TLV8 input.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("truncated TLV8 item at offset {offset}")]
pub struct TlvDecodeError {
    /// Byte offset of the item that ran past the end.
    pub offset: usize,
}

/// Marks a stored item whose value is 255 bytes or longer: its length follows as a native
/// `usize`, little-endian.
const LONG: u8 = 255;
const LONG_LEN: usize = size_of::<usize>();

/// An ordered list of TLV items, with fragmented values already joined.
///
/// The items are kept one after another in one buffer, as `type(1) | length | value`, the
/// length one byte when it is below 255 and otherwise 255 followed by the length as a
/// `usize`. A decoded list so takes the memory of its input, plus a `usize` for each value of
/// 255 bytes or more (which took at least 257 bytes of input), whatever the size of its
/// items; an allocation for each item cost 30 times the input for items of a byte or two.
#[derive(Clone, Default, PartialEq, Eq)]
pub struct Tlv8 {
    items: Vec<u8>,
}

impl std::fmt::Debug for Tlv8 {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_list().entries(self.iter()).finish()
    }
}

impl Tlv8 {
    /// An empty list.
    pub fn new() -> Self {
        Self::default()
    }

    /// Appends an item (builder style).
    #[must_use]
    pub fn with(mut self, kind: TlvType, value: impl AsRef<[u8]>) -> Self {
        self.push(kind, value);
        self
    }

    /// Appends a one-byte item (builder style).
    #[must_use]
    pub fn with_u8(self, kind: TlvType, value: u8) -> Self {
        self.with(kind, [value])
    }

    /// Appends an item.
    pub fn push(&mut self, kind: TlvType, value: impl AsRef<[u8]>) {
        let value = value.as_ref();
        self.items.push(kind as u8);
        match u8::try_from(value.len()) {
            Ok(len) if len != LONG => self.items.push(len),
            _ => {
                self.items.push(LONG);
                self.items.extend_from_slice(&value.len().to_le_bytes());
            }
        }
        self.items.extend_from_slice(value);
    }

    /// The first value of `kind`.
    pub fn get(&self, kind: TlvType) -> Option<&[u8]> {
        self.iter().find(|(t, _)| *t == kind as u8).map(|(_, v)| v)
    }

    /// The first value of `kind` as a single byte.
    pub fn get_u8(&self, kind: TlvType) -> Option<u8> {
        self.get(kind).and_then(|v| match v {
            [b] => Some(*b),
            _ => None,
        })
    }

    /// The first value of `kind` as a little-endian integer of up to 8 bytes (HAP integers
    /// are little-endian and minimally sized).
    pub fn get_uint(&self, kind: TlvType) -> Option<u64> {
        self.get(kind).and_then(|v| {
            (v.len() <= 8).then(|| {
                v.iter()
                    .rev()
                    .fold(0u64, |acc, &b| (acc << 8) | u64::from(b))
            })
        })
    }

    /// Iterates over `(type, value)` pairs in order, separators included.
    pub fn iter(&self) -> impl Iterator<Item = (u8, &[u8])> {
        let mut rest = &self.items[..];
        std::iter::from_fn(move || {
            let (&[kind, len], tail) = rest.split_first_chunk()?;
            let (len, tail) = if len == LONG {
                let (len, tail) = tail.split_first_chunk()?;
                (usize::from_le_bytes(*len), tail)
            } else {
                (usize::from(len), tail)
            };
            let (value, tail) = tail.split_at_checked(len)?;
            rest = tail;
            Some((kind, value))
        })
    }

    /// Serializes, fragmenting long values and separating adjacent same-type items.
    pub fn encode(&self) -> Bytes {
        let mut out = BytesMut::new();
        let mut previous: Option<u8> = None;
        for (kind, value) in self.iter() {
            if previous == Some(kind) && kind != TlvType::Separator as u8 {
                out.put_u8(TlvType::Separator as u8);
                out.put_u8(0);
            }
            if value.is_empty() {
                out.put_u8(kind);
                out.put_u8(0);
            }
            for chunk in value.chunks(255) {
                out.put_u8(kind);
                // `chunks(255)` guarantees the length fits.
                out.put_u8(u8::try_from(chunk.len()).unwrap_or(u8::MAX));
                out.put_slice(chunk);
            }
            previous = Some(kind);
        }
        out.freeze()
    }

    /// Parses, joining fragments: an item of the same type as the previous one continues it
    /// when the previous fragment was exactly 255 bytes long.
    pub fn decode(bytes: &[u8]) -> Result<Self, TlvDecodeError> {
        // Fragments are appended in place: copying the joined value for every fragment
        // would be quadratic in the request size. The buffer is sized for the longest
        // result (see `Tlv8`), so it is allocated once.
        let mut items = Vec::with_capacity(bytes.len() + bytes.len() / 257 * LONG_LEN);
        // While the last fragment was 255 bytes: its type, and where the length of the value
        // it belongs to is stored.
        let mut open: Option<(u8, usize)> = None;
        let mut offset = 0;
        while offset < bytes.len() {
            let header = bytes
                .get(offset..offset + 2)
                .ok_or(TlvDecodeError { offset })?;
            let (kind, len) = (header[0], header[1]);
            let value = bytes
                .get(offset + 2..offset + 2 + usize::from(len))
                .ok_or(TlvDecodeError { offset })?;
            let length_at = match open {
                Some((open_kind, length_at)) if open_kind == kind => Some(length_at),
                _ => {
                    items.push(kind);
                    if len == 255 {
                        // A value starting with a full fragment may go on: its length is
                        // stored long, and updated as its fragments arrive.
                        items.push(LONG);
                        items.extend_from_slice(&[0; LONG_LEN]);
                        Some(items.len() - LONG_LEN)
                    } else {
                        items.push(len);
                        None
                    }
                }
            };
            items.extend_from_slice(value);
            if let Some(length_at) = length_at {
                let joined = items.len() - length_at - LONG_LEN;
                if let Some(stored) = items.get_mut(length_at..length_at + LONG_LEN) {
                    stored.copy_from_slice(&joined.to_le_bytes());
                }
            }
            open = length_at
                .filter(|_| len == 255)
                .map(|length_at| (kind, length_at));
            offset += 2 + usize::from(len);
        }
        Ok(Self { items })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn encodes_simple_items() {
        let tlv = Tlv8::new()
            .with_u8(TlvType::State, 1)
            .with_u8(TlvType::Method, 0);
        assert_eq!(tlv.encode().as_ref(), [0x06, 0x01, 0x01, 0x00, 0x01, 0x00]);
    }

    #[test]
    fn fragments_and_rejoins_long_values() {
        let long: Vec<u8> = (0..300u16).map(|i| (i % 251) as u8).collect();
        let tlv = Tlv8::new()
            .with(TlvType::PublicKey, long.clone())
            .with_u8(TlvType::State, 2);
        let encoded = tlv.encode();
        // 255-byte fragment, 45-byte fragment, then the state item.
        assert_eq!(encoded.len(), 2 + 255 + 2 + 45 + 3);
        assert_eq!(&encoded[..2], &[0x03, 0xFF]);
        assert_eq!(&encoded[257..259], &[0x03, 45]);
        let decoded = Tlv8::decode(&encoded).unwrap();
        assert_eq!(
            decoded.get(TlvType::PublicKey).map(<[u8]>::to_vec),
            Some(long)
        );
        assert_eq!(decoded.get_u8(TlvType::State), Some(2));
    }

    #[test]
    fn exactly_255_byte_value_round_trips() {
        let value = vec![0xAB; 255];
        let tlv = Tlv8::new()
            .with(TlvType::EncryptedData, value.clone())
            .with_u8(TlvType::State, 5);
        let decoded = Tlv8::decode(&tlv.encode()).unwrap();
        assert_eq!(
            decoded.get(TlvType::EncryptedData).map(<[u8]>::to_vec),
            Some(value)
        );
        assert_eq!(decoded.get_u8(TlvType::State), Some(5));
    }

    #[test]
    fn separates_adjacent_same_type_items() {
        let tlv = Tlv8::new()
            .with(TlvType::Identifier, &b"a"[..])
            .with(TlvType::Identifier, &b"b"[..]);
        let encoded = tlv.encode();
        assert_eq!(
            encoded.as_ref(),
            [0x01, 0x01, b'a', 0xFF, 0x00, 0x01, 0x01, b'b']
        );
        let decoded = Tlv8::decode(&encoded).unwrap();
        let ids: Vec<_> = decoded
            .iter()
            .filter(|(t, _)| *t == TlvType::Identifier as u8)
            .map(|(_, v)| v)
            .collect();
        assert_eq!(ids, [b"a", b"b"]);
    }

    #[test]
    fn empty_value_is_encoded() {
        let tlv = Tlv8::new().with(TlvType::Separator, Bytes::new());
        assert_eq!(tlv.encode().as_ref(), [0xFF, 0x00]);
    }

    #[test]
    fn reads_little_endian_integers() {
        let tlv = Tlv8::new().with(TlvType::Flags, vec![0x10, 0x00, 0x00, 0x01]);
        assert_eq!(tlv.get_uint(TlvType::Flags), Some(0x0100_0010));
        assert_eq!(tlv.get_u8(TlvType::Flags), None);
    }

    /// A pairing request as large as the control connection accepts (16 MiB), all of it one
    /// value in 255-byte fragments. Joining them used to copy the value so far for every
    /// fragment: 11.7 s for this input in a release build.
    #[test]
    fn joins_a_value_of_many_fragments() {
        let value: Vec<u8> = (0..16 * 1024 * 1024u32).map(|i| (i % 253) as u8).collect();
        let wire = Tlv8::new()
            .with(TlvType::EncryptedData, value.clone())
            .with_u8(TlvType::State, 3)
            .encode();
        let decoded = Tlv8::decode(&wire).unwrap();
        assert_eq!(decoded.iter().count(), 2);
        assert_eq!(decoded.get(TlvType::EncryptedData), Some(&value[..]));
        assert_eq!(decoded.get_u8(TlvType::State), Some(3));
    }

    /// The decoder before items were kept in one buffer (one allocation per item, then a
    /// `Bytes` each), kept to check that the compact one reads every input the same way.
    fn reference_decode(bytes: &[u8]) -> Result<Vec<(u8, Vec<u8>)>, TlvDecodeError> {
        let mut items: Vec<(u8, Vec<u8>)> = Vec::new();
        let mut offset = 0;
        let mut last_fragment_full = false;
        while offset < bytes.len() {
            let header = bytes
                .get(offset..offset + 2)
                .ok_or(TlvDecodeError { offset })?;
            let (kind, len) = (header[0], usize::from(header[1]));
            let value = bytes
                .get(offset + 2..offset + 2 + len)
                .ok_or(TlvDecodeError { offset })?;
            match items.last_mut() {
                Some((last_kind, last_value)) if *last_kind == kind && last_fragment_full => {
                    last_value.extend_from_slice(value);
                }
                _ => items.push((kind, value.to_vec())),
            }
            last_fragment_full = len == 255;
            offset += 2 + len;
        }
        Ok(items)
    }

    /// Random inputs built from the fragment shapes that matter (empty, one byte, one short
    /// of full, full, of two types and the separator, runs of one type) and cut at random
    /// points: decoded items and errors match the reference decoder, and encoding the items
    /// and decoding that gives them back.
    #[test]
    fn decodes_like_the_reference_decoder() {
        let mut state = 0x2545_f491_4f6c_dd1du64;
        let mut next = move |bound: usize| {
            // xorshift64*
            state ^= state >> 12;
            state ^= state << 25;
            state ^= state >> 27;
            let value = state.wrapping_mul(0x2545_f491_4f6c_dd1d) >> 33;
            usize::try_from(value).unwrap() % bound
        };
        for _ in 0..4000 {
            let mut input = Vec::new();
            for _ in 0..next(12) {
                let kind = [0x01, 0x02, 0xFF][next(3)];
                let len = [0, 1, 254, 255, 255, 255][next(6)];
                input.push(kind);
                input.push(u8::try_from(len).unwrap());
                let at = input.len();
                input.extend((0..len).map(|i| u8::try_from((i + at) % 256).unwrap()));
            }
            if next(4) == 0 {
                input.truncate(next(input.len() + 1));
            }
            let expected = reference_decode(&input);
            let decoded = Tlv8::decode(&input);
            let items = decoded
                .as_ref()
                .map(|tlv| {
                    tlv.iter()
                        .map(|(kind, value)| (kind, value.to_vec()))
                        .collect::<Vec<_>>()
                })
                .map_err(TlvDecodeError::clone);
            assert_eq!(items, expected.clone(), "{input:02x?}");
            if let Ok(tlv) = decoded {
                let reencoded = Tlv8::decode(&tlv.encode()).unwrap();
                let separators = |items: &Vec<(u8, Vec<u8>)>| -> Vec<(u8, Vec<u8>)> {
                    items.iter().filter(|(k, _)| *k != 0xFF).cloned().collect()
                };
                let again: Vec<_> = reencoded.iter().map(|(k, v)| (k, v.to_vec())).collect();
                assert_eq!(separators(&again), separators(&expected.unwrap()));
            }
        }
    }

    #[test]
    fn built_and_decoded_lists_are_equal() {
        let long = vec![7u8; 600];
        let built = Tlv8::new()
            .with_u8(TlvType::State, 3)
            .with(TlvType::EncryptedData, &long)
            .with(TlvType::Proof, [0u8; 255])
            .with(TlvType::Identifier, b"");
        let decoded = Tlv8::decode(&built.encode()).unwrap();
        assert_eq!(decoded, built);
        assert_eq!(decoded.get(TlvType::EncryptedData), Some(&long[..]));
        assert_eq!(decoded.get(TlvType::Proof), Some(&[0u8; 255][..]));
        assert_eq!(decoded.get(TlvType::Identifier), Some(&[][..]));
    }

    /// A decoded list is one buffer and nothing else, so its memory is that buffer's
    /// capacity: at most 1.04 times the input for item shapes at the largest pairing body the
    /// receiver reads (64 KiB). The shapes: empty items, one-byte items, single 255-byte
    /// fragments of alternating types (each a value as long as one fragment, the longest
    /// header for its size), a full fragment continued by an empty one, and one value spread
    /// over 255 fragments. An allocation for each item held 36 times the input for empty
    /// items and 30 times for one-byte items.
    #[test]
    fn decoded_memory_is_about_the_input() {
        const _: () = assert!(size_of::<Tlv8>() == size_of::<Vec<u8>>());
        const BODY: usize = 64 * 1024;
        let fill = |item: &[u8]| -> Vec<u8> { item.repeat(BODY / item.len()) };
        let full = |kind: u8| -> Vec<u8> {
            let mut item = vec![kind, 255];
            item.extend(std::iter::repeat_n(0xA5, 255));
            item
        };
        let alternating_full = [full(0x01), full(0x02)].concat();
        let continued = [full(0x01), vec![0x01, 0], full(0x02), vec![0x02, 0]].concat();
        let one_value = Tlv8::new()
            .with(TlvType::EncryptedData, vec![0x5A; BODY - 2 * 257])
            .encode()
            .to_vec();
        for (name, input) in [
            ("empty items", fill(&[0x06, 0])),
            ("one-byte items", fill(&[0x06, 1, 1])),
            ("full fragments", fill(&alternating_full)),
            ("continued fragments", fill(&continued)),
            ("one value", one_value),
        ] {
            let decoded = Tlv8::decode(&input).unwrap();
            let held = decoded.items.capacity();
            assert!(
                held * 100 <= input.len() * 104,
                "{name}: {held} bytes held for {} bytes",
                input.len()
            );
        }
    }

    #[test]
    fn rejects_truncated_input() {
        assert_eq!(Tlv8::decode(&[0x06]), Err(TlvDecodeError { offset: 0 }));
        assert_eq!(
            Tlv8::decode(&[0x06, 0x01, 0x01, 0x03, 0x05, 0x00]),
            Err(TlvDecodeError { offset: 3 })
        );
    }
}
