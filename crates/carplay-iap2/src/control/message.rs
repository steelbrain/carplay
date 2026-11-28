//! Control-session message framing.
//!
//! ```text
//! message   = 0x40 0x40 | length(2) | message_id(2) | parameter*
//! parameter = length(2) | parameter_id(2) | data
//! ```
//! Lengths are big-endian and include their own headers (6 bytes for a message, 4 for a
//! parameter). A group parameter's data is itself a sequence of parameters.

use bytes::{BufMut, Bytes, BytesMut};

/// First two bytes of every control message.
pub const START_OF_MESSAGE: [u8; 2] = [0x40, 0x40];
/// Message header length.
pub const MESSAGE_HEADER_LEN: usize = 6;
/// Parameter header length.
pub const PARAM_HEADER_LEN: usize = 4;

/// Errors decoding or encoding control messages and parameters.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum MessageError {
    /// Fewer bytes than a header needs.
    #[error("truncated control message")]
    Truncated,
    /// The message does not start with `0x40 0x40`.
    #[error("bad start-of-message bytes")]
    BadStart,
    /// The length field disagrees with the bytes available.
    #[error("length field {declared} does not match {actual} available bytes")]
    LengthMismatch {
        /// Declared length.
        declared: usize,
        /// Bytes available.
        actual: usize,
    },
    /// The encoded form would not fit in a 16-bit length.
    #[error("control message or parameter too large to encode")]
    TooLarge,
    /// A parameter has the wrong size or content for the requested type.
    #[error("parameter {id:#06x}: {reason}")]
    BadParam {
        /// Parameter identifier.
        id: u16,
        /// What was wrong.
        reason: &'static str,
    },
    /// A required parameter is absent.
    #[error("message {message:#06x} lacks required parameter {param:#06x}")]
    MissingParam {
        /// Message identifier.
        message: u16,
        /// Parameter identifier.
        param: u16,
    },
    /// A typed parser was handed a different message.
    #[error("expected message {expected:#06x}, got {actual:#06x}")]
    WrongMessage {
        /// The identifier the parser handles.
        expected: u16,
        /// The identifier it was given.
        actual: u16,
    },
}

/// One parameter: an identifier and raw data. With the `serde` feature it serializes as
/// `{"id": n, "data": "<lowercase hex>"}`.
#[derive(Debug, Clone, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize))]
pub struct Param {
    /// Parameter identifier (meaning depends on the message or enclosing group).
    pub id: u16,
    /// Raw data.
    #[cfg_attr(feature = "serde", serde(serialize_with = "serialize_hex"))]
    pub data: Bytes,
}

#[cfg(feature = "serde")]
fn serialize_hex<S: serde::Serializer>(data: &Bytes, serializer: S) -> Result<S::Ok, S::Error> {
    use std::fmt::Write as _;
    let hex = data
        .iter()
        .fold(String::with_capacity(data.len() * 2), |mut out, byte| {
            // Writing to a String cannot fail.
            let _ = write!(out, "{byte:02x}");
            out
        });
    serializer.serialize_str(&hex)
}

impl Param {
    /// A parameter with no data (a flag).
    pub fn none(id: u16) -> Self {
        Self {
            id,
            data: Bytes::new(),
        }
    }

    /// A parameter with raw data.
    pub fn blob(id: u16, data: impl Into<Bytes>) -> Self {
        Self {
            id,
            data: data.into(),
        }
    }

    /// An 8-bit unsigned integer (also used for enums).
    pub fn u8(id: u16, value: u8) -> Self {
        Self::blob(id, vec![value])
    }

    /// A boolean, encoded as one byte (0 or 1).
    pub fn bool(id: u16, value: bool) -> Self {
        Self::u8(id, u8::from(value))
    }

    /// An 8-bit signed integer.
    pub fn i8(id: u16, value: i8) -> Self {
        Self::blob(id, value.to_be_bytes().to_vec())
    }

    /// A 16-bit signed integer, big-endian two's complement.
    pub fn i16(id: u16, value: i16) -> Self {
        Self::blob(id, value.to_be_bytes().to_vec())
    }

    /// A 16-bit unsigned integer, big-endian.
    pub fn u16(id: u16, value: u16) -> Self {
        Self::blob(id, value.to_be_bytes().to_vec())
    }

    /// A 32-bit unsigned integer, big-endian.
    pub fn u32(id: u16, value: u32) -> Self {
        Self::blob(id, value.to_be_bytes().to_vec())
    }

    /// A 64-bit unsigned integer, big-endian.
    pub fn u64(id: u16, value: u64) -> Self {
        Self::blob(id, value.to_be_bytes().to_vec())
    }

    /// A UTF-8 string, NUL-terminated on the wire.
    pub fn utf8(id: u16, value: &str) -> Self {
        let mut data = Vec::with_capacity(value.len() + 1);
        data.extend_from_slice(value.as_bytes());
        data.push(0);
        Self::blob(id, data)
    }

    /// A list of 16-bit identifiers, each big-endian (e.g. supported message IDs).
    pub fn u16_list(id: u16, values: &[u16]) -> Self {
        Self::blob(
            id,
            values
                .iter()
                .flat_map(|v| v.to_be_bytes())
                .collect::<Vec<_>>(),
        )
    }

    /// A group of nested parameters.
    pub fn group(id: u16, params: &[Param]) -> Result<Self, MessageError> {
        let mut data = BytesMut::new();
        encode_params(params, &mut data)?;
        Ok(Self::blob(id, data.freeze()))
    }

    /// Reads an 8-bit value.
    pub fn as_u8(&self) -> Result<u8, MessageError> {
        self.fixed::<1>().map(|b| b[0])
    }

    /// Reads a boolean.
    pub fn as_bool(&self) -> Result<bool, MessageError> {
        self.as_u8().map(|b| b != 0)
    }

    /// Reads an 8-bit signed value.
    pub fn as_i8(&self) -> Result<i8, MessageError> {
        self.fixed::<1>().map(i8::from_be_bytes)
    }

    /// Reads a 16-bit signed value.
    pub fn as_i16(&self) -> Result<i16, MessageError> {
        self.fixed::<2>().map(i16::from_be_bytes)
    }

    /// Reads a 16-bit value.
    pub fn as_u16(&self) -> Result<u16, MessageError> {
        self.fixed::<2>().map(u16::from_be_bytes)
    }

    /// Reads a 32-bit value.
    pub fn as_u32(&self) -> Result<u32, MessageError> {
        self.fixed::<4>().map(u32::from_be_bytes)
    }

    /// Reads a 64-bit value.
    pub fn as_u64(&self) -> Result<u64, MessageError> {
        self.fixed::<8>().map(u64::from_be_bytes)
    }

    /// Reads a NUL-terminated UTF-8 string: the text before the first NUL, so padding after
    /// the terminator is not part of it. A missing terminator is tolerated.
    pub fn as_utf8(&self) -> Result<&str, MessageError> {
        let end = self
            .data
            .iter()
            .position(|&byte| byte == 0)
            .unwrap_or(self.data.len());
        std::str::from_utf8(&self.data[..end]).map_err(|_| MessageError::BadParam {
            id: self.id,
            reason: "not UTF-8",
        })
    }

    /// Reads a list of 16-bit values.
    pub fn as_u16_list(&self) -> Result<Vec<u16>, MessageError> {
        let (pairs, rest) = self.data.as_chunks::<2>();
        if !rest.is_empty() {
            return Err(MessageError::BadParam {
                id: self.id,
                reason: "odd length for a 16-bit list",
            });
        }
        Ok(pairs.iter().map(|&pair| u16::from_be_bytes(pair)).collect())
    }

    /// Parses the data as nested parameters.
    pub fn as_group(&self) -> Result<Vec<Param>, MessageError> {
        decode_params(&self.data)
    }

    fn fixed<const N: usize>(&self) -> Result<[u8; N], MessageError> {
        <[u8; N]>::try_from(self.data.as_ref()).map_err(|_| MessageError::BadParam {
            id: self.id,
            reason: "unexpected length",
        })
    }
}

/// A control-session message.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Message {
    /// Message identifier.
    pub id: u16,
    /// Parameters in wire order.
    pub params: Vec<Param>,
}

impl Message {
    /// A message with the given parameters.
    pub fn new(id: u16, params: Vec<Param>) -> Self {
        Self { id, params }
    }

    /// Serializes the message.
    pub fn encode(&self) -> Result<Bytes, MessageError> {
        let mut body = BytesMut::new();
        encode_params(&self.params, &mut body)?;
        let len =
            u16::try_from(MESSAGE_HEADER_LEN + body.len()).map_err(|_| MessageError::TooLarge)?;
        let mut out = BytesMut::with_capacity(usize::from(len));
        out.put_slice(&START_OF_MESSAGE);
        out.put_u16(len);
        out.put_u16(self.id);
        out.put_slice(&body);
        Ok(out.freeze())
    }

    /// Parses exactly one message occupying all of `bytes`.
    pub fn decode(bytes: &[u8]) -> Result<Self, MessageError> {
        if bytes.len() < MESSAGE_HEADER_LEN {
            return Err(MessageError::Truncated);
        }
        if bytes[..2] != START_OF_MESSAGE {
            return Err(MessageError::BadStart);
        }
        let declared = usize::from(u16::from_be_bytes([bytes[2], bytes[3]]));
        if declared != bytes.len() {
            return Err(MessageError::LengthMismatch {
                declared,
                actual: bytes.len(),
            });
        }
        Ok(Self {
            id: u16::from_be_bytes([bytes[4], bytes[5]]),
            params: decode_params(&bytes[MESSAGE_HEADER_LEN..])?,
        })
    }

    /// First parameter with `id`.
    pub fn param(&self, id: u16) -> Option<&Param> {
        self.params.iter().find(|p| p.id == id)
    }

    /// First parameter with `id`, or an error naming it.
    pub fn require(&self, id: u16) -> Result<&Param, MessageError> {
        self.param(id).ok_or(MessageError::MissingParam {
            message: self.id,
            param: id,
        })
    }

    /// All parameters with `id`, in order.
    pub fn params_with_id(&self, id: u16) -> impl Iterator<Item = &Param> {
        self.params.iter().filter(move |p| p.id == id)
    }

    /// Checks that this is message `id`.
    pub fn expect_id(&self, id: u16) -> Result<(), MessageError> {
        if self.id == id {
            Ok(())
        } else {
            Err(MessageError::WrongMessage {
                expected: id,
                actual: self.id,
            })
        }
    }
}

/// Finds the first parameter with `id` in a parsed group.
pub(crate) fn find_param(params: &[Param], id: u16) -> Option<&Param> {
    params.iter().find(|p| p.id == id)
}

/// Finds the first parameter with `id` in a parsed group, or reports it missing.
pub(crate) fn require_in_group<'a>(
    params: &'a [Param],
    group: u16,
    id: u16,
    reason: &'static str,
) -> Result<&'a Param, MessageError> {
    find_param(params, id).ok_or(MessageError::BadParam { id: group, reason })
}

fn encode_params(params: &[Param], out: &mut BytesMut) -> Result<(), MessageError> {
    for param in params {
        let len = u16::try_from(PARAM_HEADER_LEN + param.data.len())
            .map_err(|_| MessageError::TooLarge)?;
        out.put_u16(len);
        out.put_u16(param.id);
        out.put_slice(&param.data);
    }
    Ok(())
}

fn decode_params(mut bytes: &[u8]) -> Result<Vec<Param>, MessageError> {
    let mut params = Vec::new();
    while !bytes.is_empty() {
        if bytes.len() < PARAM_HEADER_LEN {
            return Err(MessageError::Truncated);
        }
        let len = usize::from(u16::from_be_bytes([bytes[0], bytes[1]]));
        if len < PARAM_HEADER_LEN || len > bytes.len() {
            return Err(MessageError::LengthMismatch {
                declared: len,
                actual: bytes.len(),
            });
        }
        params.push(Param {
            id: u16::from_be_bytes([bytes[2], bytes[3]]),
            data: Bytes::copy_from_slice(&bytes[PARAM_HEADER_LEN..len]),
        });
        bytes = &bytes[len..];
    }
    Ok(params)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn encodes_exact_bytes() {
        let message = Message::new(
            0xAA01,
            vec![Param::blob(0, vec![0xDE, 0xAD]), Param::utf8(1, "Hi")],
        );
        assert_eq!(
            message.encode().unwrap().as_ref(),
            [
                0x40, 0x40, 0x00, 0x13, 0xAA, 0x01, // header, len 19
                0x00, 0x06, 0x00, 0x00, 0xDE, 0xAD, // param 0
                0x00, 0x07, 0x00, 0x01, b'H', b'i', 0x00, // param 1
            ]
        );
    }

    #[test]
    fn empty_message_is_header_only() {
        let bytes = Message::new(0x1D00, vec![]).encode().unwrap();
        assert_eq!(bytes.as_ref(), [0x40, 0x40, 0x00, 0x06, 0x1D, 0x00]);
        assert_eq!(
            Message::decode(&bytes).unwrap(),
            Message::new(0x1D00, vec![])
        );
    }

    #[test]
    fn round_trips_typed_values_and_groups() {
        let group = Param::group(
            17,
            &[
                Param::u16(0, 0x1234),
                Param::none(2),
                Param::blob(3, vec![1, 2, 3, 4, 5, 6]),
            ],
        )
        .unwrap();
        let message = Message::new(
            0x1D01,
            vec![
                Param::u8(8, 2),
                Param::bool(9, true),
                Param::u32(10, 0xDEAD_BEEF),
                Param::u64(11, u64::MAX - 1),
                Param::u16_list(6, &[0xAA00, 0x1D01]),
                group,
            ],
        );
        let decoded = Message::decode(&message.encode().unwrap()).unwrap();
        assert_eq!(decoded, message);
        assert_eq!(decoded.require(8).unwrap().as_u8(), Ok(2));
        assert_eq!(decoded.require(9).unwrap().as_bool(), Ok(true));
        assert_eq!(decoded.require(10).unwrap().as_u32(), Ok(0xDEAD_BEEF));
        assert_eq!(decoded.require(11).unwrap().as_u64(), Ok(u64::MAX - 1));
        assert_eq!(
            decoded.require(6).unwrap().as_u16_list(),
            Ok(vec![0xAA00, 0x1D01])
        );
        let inner = decoded.require(17).unwrap().as_group().unwrap();
        assert_eq!(inner[0].as_u16(), Ok(0x1234));
        assert!(inner[1].data.is_empty());
    }

    #[test]
    fn utf8_tolerates_missing_terminator() {
        assert_eq!(Param::blob(1, &b"abc"[..]).as_utf8(), Ok("abc"));
        assert_eq!(Param::utf8(1, "abc").as_utf8(), Ok("abc"));
        assert!(Param::blob(1, vec![0xFF]).as_utf8().is_err());
    }

    #[test]
    fn utf8_ends_at_the_first_nul() {
        // Padding after the terminator (one accessory sends "en\0\0") is not text.
        assert_eq!(Param::blob(1, &b"en\0\0"[..]).as_utf8(), Ok("en"));
        assert_eq!(Param::blob(1, &b"\0\0"[..]).as_utf8(), Ok(""));
        assert_eq!(Param::blob(1, &b"ab\0\xFF"[..]).as_utf8(), Ok("ab"));
        assert!(Param::blob(1, &b"\xFF\0"[..]).as_utf8().is_err());
    }

    #[test]
    fn rejects_malformed_messages() {
        assert_eq!(Message::decode(&[0x40, 0x40]), Err(MessageError::Truncated));
        assert_eq!(
            Message::decode(&[0x41, 0x40, 0, 6, 0, 0]),
            Err(MessageError::BadStart)
        );
        assert!(matches!(
            Message::decode(&[0x40, 0x40, 0, 7, 0, 0]),
            Err(MessageError::LengthMismatch { .. })
        ));
        // Parameter length shorter than its own header.
        assert!(matches!(
            Message::decode(&[0x40, 0x40, 0, 10, 0, 0, 0, 2, 0, 0]),
            Err(MessageError::LengthMismatch { .. })
        ));
        // Parameter length running past the message.
        assert!(matches!(
            Message::decode(&[0x40, 0x40, 0, 10, 0, 0, 0, 9, 0, 0]),
            Err(MessageError::LengthMismatch { .. })
        ));
    }

    #[test]
    fn lengths_at_the_16_bit_limit() {
        // The largest message: a 6-byte header and one 65529-byte parameter.
        let largest = Message::new(1, vec![Param::blob(0, vec![0xA5; 65_525])]);
        let bytes = largest.encode().unwrap();
        assert_eq!(bytes.len(), usize::from(u16::MAX));
        assert_eq!(bytes[..8], [0x40, 0x40, 0xFF, 0xFF, 0x00, 0x01, 0xFF, 0xF9]);
        assert_eq!(Message::decode(&bytes), Ok(largest));
        assert_eq!(
            Message::new(1, vec![Param::blob(0, vec![0; 65_526])]).encode(),
            Err(MessageError::TooLarge)
        );
        // The largest parameter is 65535 bytes, header included.
        assert!(Param::group(1, &[Param::blob(0, vec![0; 65_531])]).is_ok());
        assert_eq!(
            Param::group(1, &[Param::blob(0, vec![0; 65_532])]),
            Err(MessageError::TooLarge)
        );
        // The smallest parameter is its header alone.
        assert_eq!(
            Message::decode(&[0x40, 0x40, 0x00, 0x0A, 0x00, 0x01, 0x00, 0x04, 0x00, 0x09]),
            Ok(Message::new(1, vec![Param::none(9)]))
        );
    }

    #[test]
    fn typed_reads_check_length() {
        assert!(Param::blob(1, vec![1, 2, 3]).as_u16().is_err());
        assert!(Param::blob(1, vec![1, 2, 3]).as_u16_list().is_err());
        let missing = Message::new(5, vec![]).require(7).unwrap_err();
        assert_eq!(
            missing,
            MessageError::MissingParam {
                message: 5,
                param: 7
            }
        );
    }
}
