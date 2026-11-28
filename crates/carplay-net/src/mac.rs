//! 48-bit MAC address helpers.
//!
//! MAC addresses are plain `[u8; 6]` arrays throughout this crate ([`MacAddr`]); these
//! helpers convert to and from the usual `aa:bb:cc:dd:ee:ff` text form.

use std::fmt::Write as _;

/// A 48-bit IEEE 802 MAC address.
pub type MacAddr = [u8; 6];

/// Formats a MAC address as lowercase colon-separated hex (`aa:bb:cc:dd:ee:ff`).
pub fn format(mac: &MacAddr) -> String {
    let mut out = String::with_capacity(17);
    for (i, byte) in mac.iter().enumerate() {
        if i > 0 {
            out.push(':');
        }
        // Writing to a String cannot fail.
        let _ = write!(out, "{byte:02x}");
    }
    out
}

/// Parses `aa:bb:cc:dd:ee:ff` (also accepts `-` as the separator; case-insensitive).
pub fn parse(text: &str) -> Option<MacAddr> {
    let mut mac = [0u8; 6];
    let mut parts = text.trim().split([':', '-']);
    for byte in &mut mac {
        let part = parts.next()?;
        // `from_str_radix` alone would also take a sign (`+a`).
        if part.len() != 2 || !part.bytes().all(|b| b.is_ascii_hexdigit()) {
            return None;
        }
        *byte = u8::from_str_radix(part, 16).ok()?;
    }
    if parts.next().is_some() {
        return None;
    }
    Some(mac)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trip() {
        let mac = [0x9c, 0x12, 0x21, 0xd7, 0x25, 0x80];
        assert_eq!(format(&mac), "9c:12:21:d7:25:80");
        assert_eq!(parse("9c:12:21:d7:25:80"), Some(mac));
        assert_eq!(parse("9C-12-21-D7-25-80"), Some(mac));
    }

    #[test]
    fn rejects_malformed() {
        assert_eq!(parse(""), None);
        assert_eq!(parse("9c:12:21:d7:25"), None);
        assert_eq!(parse("9c:12:21:d7:25:80:00"), None);
        assert_eq!(parse("9c:12:21:d7:25:8"), None);
        assert_eq!(parse("9c:12:21:d7:25:zz"), None);
        assert_eq!(parse("+c:12:21:d7:25:80"), None);
    }
}
