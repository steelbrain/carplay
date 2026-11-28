//! Lenient accessors for plist values: phones and head units disagree on integer widths and
//! some old peers send numbers as strings.

use std::cell::Cell;
use std::fmt;

use plist::{Dictionary, Value};
use serde::de::{self, DeserializeSeed, Deserializer, MapAccess, SeqAccess, Visitor};

/// A body that should be a plist dictionary is not.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("body is not a plist dictionary")]
pub struct NotADictionary;

/// Most values (keys included) a body may hold once parsed. A binary plist may refer to one
/// object many times, so a few hundred bytes can describe billions of values; what phones
/// send holds a few hundred.
const MAX_VALUES: usize = 100_000;
/// Deepest nesting a body may have: building and dropping a value recurse once per level, so
/// a few thousand levels overflow a task's stack. What phones send nests about five deep.
const MAX_DEPTH: usize = 32;
/// Most bytes of data and strings (keys included) a body may hold once parsed. A value is
/// held once for every reference to it, so under [`MAX_VALUES`] a body of a few megabytes
/// could still hold a terabyte; what phones send holds a few kilobytes.
const MAX_BYTES: usize = 16 * 1024 * 1024;

/// Parses a binary or XML plist whose root is a dictionary. An empty body is an empty
/// dictionary. A body over [`MAX_VALUES`], [`MAX_DEPTH`] or [`MAX_BYTES`] is refused before
/// any value is built, and a binary one whose object table lists more than [`MAX_VALUES`]
/// objects or collection entries before the parser reads that table.
pub fn parse_dictionary(body: &[u8]) -> Result<Dictionary, NotADictionary> {
    if body.is_empty() {
        return Ok(Dictionary::new());
    }
    if !binary_table_within_limits(body) {
        return Err(NotADictionary);
    }
    plist::from_bytes::<WithinLimits>(body).map_err(|_| NotADictionary)?;
    plist::from_bytes::<Value>(body)
        .ok()
        .and_then(Value::into_dictionary)
        .ok_or(NotADictionary)
}

/// Whether a binary plist's object table lists at most [`MAX_VALUES`] objects, and its arrays
/// and dictionaries at most [`MAX_VALUES`] entries in all (a dictionary entry is a key and a
/// value). The parser reserves 8 bytes or more for each object and each entry as it reads
/// them, before anything is counted: one array of 1-byte references in a 16 MiB body had it reserve
/// 128 MiB, and a table of 16 million objects 144 MiB. A body holding more would expand past
/// [`MAX_VALUES`] anyway (each object reached is a value, and so is each entry of a collection
/// reached), unless it holds objects nothing refers to, which encoders do not write. Anything
/// else (XML, a table that cannot be read) is left to the parser.
fn binary_table_within_limits(body: &[u8]) -> bool {
    fn big_endian(bytes: &[u8]) -> u64 {
        bytes.iter().fold(0, |n, b| n << 8 | u64::from(*b))
    }
    /// `len` bytes at `at`, big-endian; `None` past the end.
    fn read(body: &[u8], at: u64, len: usize) -> Option<u64> {
        let at = usize::try_from(at).ok()?;
        body.get(at..at.checked_add(len)?).map(big_endian)
    }
    const TRAILER_LEN: usize = 32;
    let max = u64::try_from(MAX_VALUES).unwrap_or(u64::MAX);
    if !body.starts_with(b"bplist00") || body.len() < 8 + TRAILER_LEN {
        return true;
    }
    // 6 unused bytes, offset size, reference size, object count, root object, table offset.
    let trailer = &body[body.len() - TRAILER_LEN..];
    let offset_size = trailer[6];
    let objects = big_endian(&trailer[8..16]);
    let table = big_endian(&trailer[24..32]);
    if objects > max {
        return false;
    }
    if !(1..=8).contains(&offset_size) {
        return true;
    }
    let mut entries: u64 = 0;
    for index in 0..objects {
        // An object that cannot be read is the parser's to refuse, if anything refers to it.
        let Some(offset) = index
            .checked_mul(u64::from(offset_size))
            .and_then(|at| table.checked_add(at))
            .and_then(|at| read(body, at, usize::from(offset_size)))
        else {
            continue;
        };
        let Some(marker) = read(body, offset, 1) else {
            continue;
        };
        // Arrays 0xA_ and dictionaries 0xD_; a length nibble of 0xF is followed by an
        // integer of 2^n bytes, marker 0x1n.
        let per_entry = match marker >> 4 {
            0xA => 1,
            0xD => 2,
            _ => continue,
        };
        let len = if marker & 0x0F == 0x0F {
            read(body, offset.saturating_add(1), 1)
                .and_then(|int| read(body, offset.saturating_add(2), 1 << (int & 0x03)))
        } else {
            Some(marker & 0x0F)
        };
        entries = entries.saturating_add(len.unwrap_or(0).saturating_mul(per_entry));
        if entries > max {
            return false;
        }
    }
    true
}

/// A plist walked without being kept, counting its values, levels and bytes; deserializing
/// fails as soon as the body goes over a limit, before the parser expands any more of it.
struct WithinLimits;

impl<'de> de::Deserialize<'de> for WithinLimits {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let left = Cell::new(MAX_VALUES);
        let bytes_left = Cell::new(MAX_BYTES);
        Walk {
            left: &left,
            bytes_left: &bytes_left,
            depth: 0,
        }
        .deserialize(deserializer)?;
        Ok(Self)
    }
}

#[derive(Clone, Copy)]
struct Walk<'a> {
    /// Values still allowed.
    left: &'a Cell<usize>,
    /// Bytes of data and strings still allowed.
    bytes_left: &'a Cell<usize>,
    depth: usize,
}

impl Walk<'_> {
    fn take_bytes<E: de::Error>(self, len: usize) -> Result<(), E> {
        let left = self
            .bytes_left
            .get()
            .checked_sub(len)
            .ok_or_else(|| E::custom("too many bytes"))?;
        self.bytes_left.set(left);
        Ok(())
    }
}

impl<'de> DeserializeSeed<'de> for Walk<'_> {
    type Value = ();

    fn deserialize<D: Deserializer<'de>>(self, deserializer: D) -> Result<(), D::Error> {
        let left = self
            .left
            .get()
            .checked_sub(1)
            .ok_or_else(|| de::Error::custom("too many values"))?;
        self.left.set(left);
        if self.depth > MAX_DEPTH {
            return Err(de::Error::custom("nested too deeply"));
        }
        deserializer.deserialize_any(self)
    }
}

impl<'de> Visitor<'de> for Walk<'_> {
    type Value = ();

    fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("a plist value")
    }

    fn visit_bool<E>(self, _: bool) -> Result<(), E> {
        Ok(())
    }

    fn visit_i64<E>(self, _: i64) -> Result<(), E> {
        Ok(())
    }

    fn visit_u64<E>(self, _: u64) -> Result<(), E> {
        Ok(())
    }

    fn visit_f64<E>(self, _: f64) -> Result<(), E> {
        Ok(())
    }

    fn visit_str<E: de::Error>(self, value: &str) -> Result<(), E> {
        self.take_bytes(value.len())
    }

    fn visit_bytes<E: de::Error>(self, value: &[u8]) -> Result<(), E> {
        self.take_bytes(value.len())
    }

    fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<(), A::Error> {
        let inner = Walk {
            depth: self.depth + 1,
            ..self
        };
        while seq.next_element_seed(inner)?.is_some() {}
        Ok(())
    }

    fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<(), A::Error> {
        let inner = Walk {
            depth: self.depth + 1,
            ..self
        };
        while map.next_key_seed(inner)?.is_some() {
            map.next_value_seed(inner)?;
        }
        Ok(())
    }
}

/// Serializes a value as a binary plist.
pub fn to_binary(value: &Value) -> Vec<u8> {
    let mut out = Vec::new();
    // Writing to a Vec cannot fail for well-formed values.
    let _ = plist::to_writer_binary(&mut out, value);
    out
}

/// Serializes a dictionary as a binary plist.
pub fn dictionary_to_binary(dict: Dictionary) -> Vec<u8> {
    to_binary(&Value::Dictionary(dict))
}

/// Reads an integer, accepting signed, unsigned, real and numeric-string encodings.
pub fn get_i64(dict: &Dictionary, key: &str) -> Option<i64> {
    match dict.get(key)? {
        Value::Integer(i) => i
            .as_signed()
            .or_else(|| i.as_unsigned().map(u64::cast_signed)),
        #[allow(clippy::cast_possible_truncation)]
        Value::Real(r) if r.is_finite() => Some(r.trunc() as i64),
        Value::String(s) => s.trim().parse().ok(),
        Value::Boolean(b) => Some(i64::from(*b)),
        _ => None,
    }
}

/// Reads a 64-bit identifier as unsigned, reinterpreting negative values (the phone sends
/// `streamConnectionID` as a signed plist integer).
pub fn get_u64_bits(dict: &Dictionary, key: &str) -> Option<u64> {
    match dict.get(key)? {
        Value::Integer(i) => i
            .as_unsigned()
            .or_else(|| i.as_signed().map(i64::cast_unsigned)),
        Value::String(s) => s
            .trim()
            .parse::<u64>()
            .ok()
            .or_else(|| s.trim().parse::<i64>().ok().map(i64::cast_unsigned)),
        _ => None,
    }
}

/// Reads a port number.
pub fn get_port(dict: &Dictionary, key: &str) -> Option<u16> {
    get_i64(dict, key)
        .and_then(|p| u16::try_from(p).ok())
        .filter(|&p| p != 0)
}

/// Reads a boolean, accepting integers.
pub fn get_bool(dict: &Dictionary, key: &str) -> Option<bool> {
    match dict.get(key)? {
        Value::Boolean(b) => Some(*b),
        Value::Integer(i) => i.as_signed().map(|v| v != 0),
        _ => None,
    }
}

/// Reads a finite float, accepting integers. NaN and infinities count as missing: a NaN
/// duration would panic where it becomes a `Duration`.
pub fn get_f64(dict: &Dictionary, key: &str) -> Option<f64> {
    let value = match dict.get(key)? {
        Value::Real(r) => Some(*r),
        #[allow(clippy::cast_precision_loss)]
        Value::Integer(i) => i.as_signed().map(|v| v as f64),
        Value::String(s) => s.trim().parse().ok(),
        _ => None,
    };
    value.filter(|v| v.is_finite())
}

/// Reads a string.
pub fn get_string(dict: &Dictionary, key: &str) -> Option<String> {
    dict.get(key).and_then(Value::as_string).map(str::to_owned)
}

/// Builds an integer value from anything that converts losslessly to `i64`.
pub fn int(value: impl Into<i64>) -> Value {
    Value::Integer(value.into().into())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lenient_integer_reads() {
        let mut d = Dictionary::new();
        d.insert("a".into(), Value::Integer((-5i64).into()));
        d.insert("b".into(), Value::Integer(u64::MAX.into()));
        d.insert("c".into(), Value::String(" 35449 ".into()));
        d.insert("d".into(), Value::Real(48000.0));
        assert_eq!(get_i64(&d, "a"), Some(-5));
        assert_eq!(get_u64_bits(&d, "a"), Some(u64::MAX - 4));
        assert_eq!(get_u64_bits(&d, "b"), Some(u64::MAX));
        assert_eq!(get_port(&d, "c"), Some(35449));
        assert_eq!(get_i64(&d, "d"), Some(48000));
        assert_eq!(get_i64(&d, "missing"), None);
    }

    #[test]
    fn float_reads_are_finite() {
        let mut d = Dictionary::new();
        d.insert("ms".into(), Value::Real(250.5));
        d.insert("db".into(), Value::String("-12".into()));
        d.insert("nan".into(), Value::Real(f64::NAN));
        d.insert("inf".into(), Value::Real(f64::NEG_INFINITY));
        d.insert("text".into(), Value::String("NaN".into()));
        assert_eq!(get_f64(&d, "ms"), Some(250.5));
        assert_eq!(get_f64(&d, "db"), Some(-12.0));
        for key in ["nan", "inf", "text"] {
            assert_eq!(get_f64(&d, key), None, "{key}");
        }
    }

    #[test]
    fn binary_round_trip() {
        let mut d = Dictionary::new();
        d.insert("eventPort".into(), int(35449));
        let bytes = dictionary_to_binary(d.clone());
        assert!(bytes.starts_with(b"bplist00"));
        assert_eq!(parse_dictionary(&bytes).unwrap(), d);
        // Every kind of value passes the limits unchanged.
        let mut inner = Dictionary::new();
        inner.insert("png".into(), Value::Data(vec![0x89, b'P', b'N', b'G']));
        inner.insert("at".into(), Value::Date(std::time::UNIX_EPOCH.into()));
        inner.insert("uid".into(), Value::Uid(plist::Uid::new(7)));
        inner.insert("gain".into(), Value::Real(-12.5));
        inner.insert("on".into(), Value::Boolean(true));
        inner.insert("id".into(), Value::Integer((-5i64).into()));
        d.insert(
            "streams".into(),
            Value::Array(vec![Value::Dictionary(inner), "x".into()]),
        );
        assert_eq!(
            parse_dictionary(&dictionary_to_binary(d.clone())).unwrap(),
            d
        );
        assert_eq!(parse_dictionary(b"").unwrap(), Dictionary::new());
        assert!(parse_dictionary(b"not a plist").is_err());
    }

    /// A binary plist `{"a": object 2}` followed by `objects` (offsets filled in), each
    /// referring to the next by index.
    fn binary_plist(objects: &[Vec<u8>]) -> Vec<u8> {
        let mut out = b"bplist00".to_vec();
        let mut offsets = Vec::new();
        for object in [&[0xD1, 1, 2][..], &[0x51, b'a']]
            .into_iter()
            .chain(objects.iter().map(Vec::as_slice))
        {
            offsets.push(u16::try_from(out.len()).unwrap());
            out.extend_from_slice(object);
        }
        let table = out.len();
        for offset in &offsets {
            out.extend(offset.to_be_bytes());
        }
        // Trailer: 2-byte offsets, 1-byte object references, object count, root 0, table.
        out.extend([0, 0, 0, 0, 0, 0, 2, 1]);
        out.extend(u64::try_from(offsets.len()).unwrap().to_be_bytes());
        out.extend(0u64.to_be_bytes());
        out.extend(u64::try_from(table).unwrap().to_be_bytes());
        out
    }

    /// An object table of `objects` entries, every one the root `{}`: 1-byte offsets.
    fn table_of(objects: usize) -> Vec<u8> {
        let mut out = b"bplist00".to_vec();
        out.push(0xD0);
        let table = out.len();
        out.resize(table + objects, 8);
        out.extend([0, 0, 0, 0, 0, 0, 1, 1]);
        out.extend(u64::try_from(objects).unwrap().to_be_bytes());
        out.extend(0u64.to_be_bytes());
        out.extend(u64::try_from(table).unwrap().to_be_bytes());
        out
    }

    #[test]
    fn a_table_listing_too_many_objects_is_refused() {
        // The parser reserves 9 bytes for each object listed: 144 MiB for a 16 MiB table,
        // whose objects need not be reached from the root.
        assert_eq!(
            parse_dictionary(&table_of(MAX_VALUES)),
            Ok(Dictionary::new())
        );
        assert_eq!(
            parse_dictionary(&table_of(MAX_VALUES + 1)),
            Err(NotADictionary)
        );
    }

    #[test]
    fn collections_listing_too_many_entries_are_refused_before_parsing() {
        // The parser reserves 8 bytes for each entry before counting any: 128 MiB for one
        // array of 1-byte references in a 16 MiB body. Here each refers to "a" (object 1).
        // `len` with a 4-byte length, then `references` references.
        let collection = |marker: u8, len: usize, references: usize| {
            let mut object = vec![marker | 0x0F, 0x12];
            object.extend(u32::try_from(len).unwrap().to_be_bytes());
            object.resize(object.len() + references, 1);
            object
        };
        let within = |object| binary_table_within_limits(&binary_plist(&[object]));
        // The root's one entry counts twice: a dictionary entry is a key and a value.
        let room = MAX_VALUES - 2;
        assert!(within(collection(0xA0, room, room)));
        assert!(!within(collection(0xA0, room + 1, room + 1)));
        assert!(within(collection(0xD0, room / 2, room)));
        assert!(!within(collection(0xD0, room / 2 + 1, room + 2)));

        // An object that cannot be read does not end the count: a table of 4-byte offsets,
        // the first past the end, the second the array.
        let mut body = b"bplist00".to_vec();
        body.extend(collection(0xA0, MAX_VALUES + 1, MAX_VALUES + 1));
        let table = body.len();
        body.extend(u32::MAX.to_be_bytes());
        body.extend(8u32.to_be_bytes());
        body.extend([0, 0, 0, 0, 0, 0, 4, 1]);
        body.extend(2u64.to_be_bytes());
        body.extend(1u64.to_be_bytes());
        body.extend(u64::try_from(table).unwrap().to_be_bytes());
        assert!(!binary_table_within_limits(&body));
    }

    #[test]
    fn a_body_that_expands_without_bound_is_refused() {
        // 20 arrays, each holding the next one twice: 165 bytes that describe 2^20 integers.
        let levels = 20u8;
        let mut objects: Vec<Vec<u8>> = (0..levels).map(|i| vec![0xA2, 3 + i, 3 + i]).collect();
        objects.push(vec![0x10, 0]);
        assert!(parse_dictionary(&binary_plist(&objects)).is_err());
        // The same shape a few levels deep is an ordinary body.
        let mut objects: Vec<Vec<u8>> = (0..4u8).map(|i| vec![0xA2, 3 + i, 3 + i]).collect();
        objects.push(vec![0x10, 0]);
        let dict = parse_dictionary(&binary_plist(&objects)).unwrap();
        assert_eq!(
            dict.get("a").and_then(Value::as_array).map(Vec::len),
            Some(2)
        );
    }

    #[test]
    fn a_body_whose_data_expands_without_bound_is_refused() {
        // `{"a": [object 3 × refs]}` and object 3, 32 KiB of data: about 33 KiB of body
        // however many times the parsed value holds the data.
        let body = |refs: u16| {
            let mut array = vec![0xAF, 0x11];
            array.extend(refs.to_be_bytes());
            array.extend(std::iter::repeat_n(3u8, usize::from(refs)));
            let mut data = vec![0x4F, 0x11];
            data.extend(0x8000u16.to_be_bytes());
            data.resize(data.len() + 0x8000, 0xA5);
            binary_plist(&[array, data])
        };
        // 600 references: 600 values, but 18.75 MiB once parsed.
        assert!(parse_dictionary(&body(600)).is_err());
        // A few are an ordinary body.
        let dict = parse_dictionary(&body(4)).unwrap();
        let array = dict.get("a").and_then(Value::as_array).unwrap();
        assert_eq!(array.len(), 4);
        assert_eq!(array[0].as_data().map(<[u8]>::len), Some(0x8000));
    }

    #[test]
    fn a_body_nested_too_deeply_is_refused() {
        // Building and dropping a value recurses once per level: a few thousand levels
        // overflow a task's stack, so anything past the limit is refused.
        let nest = |depth: usize| {
            let mut xml = String::from("<plist version=\"1.0\"><dict><key>a</key>");
            xml.push_str(&"<array>".repeat(depth));
            xml.push_str(&"</array>".repeat(depth));
            xml.push_str("</dict></plist>");
            xml
        };
        assert!(parse_dictionary(nest(MAX_DEPTH + 1).as_bytes()).is_err());
        assert!(parse_dictionary(nest(MAX_DEPTH - 1).as_bytes()).is_ok());
        // Binary: a chain of one-element arrays.
        let depth = u8::try_from(MAX_DEPTH + 1).unwrap();
        let mut objects: Vec<Vec<u8>> = (0..depth).map(|i| vec![0xA1, 3 + i]).collect();
        objects.push(vec![0x10, 0]);
        assert!(parse_dictionary(&binary_plist(&objects)).is_err());
    }
}
