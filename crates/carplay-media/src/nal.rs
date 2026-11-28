//! Codec-independent NAL unit framing shared by H.264 and HEVC: length-prefixed ("AVCC" /
//! "HVCC") buffers and Annex-B byte streams.

use crate::MediaError;

/// Iterates over the NAL units of a length-prefixed buffer (`length_size`-byte big-endian
/// length, then the NAL unit). Yields an error and stops on a truncated or zero-length unit.
pub fn length_prefixed(data: &[u8], length_size: u8) -> LengthPrefixed<'_> {
    LengthPrefixed {
        data,
        length_size: usize::from(length_size),
        failed: false,
    }
}

/// Iterator returned by [`length_prefixed`].
#[derive(Debug, Clone)]
pub struct LengthPrefixed<'a> {
    data: &'a [u8],
    length_size: usize,
    failed: bool,
}

impl<'a> Iterator for LengthPrefixed<'a> {
    type Item = Result<&'a [u8], MediaError>;

    fn next(&mut self) -> Option<Self::Item> {
        if self.failed || self.data.is_empty() {
            return None;
        }
        if !matches!(self.length_size, 1 | 2 | 4) {
            self.failed = true;
            return Some(Err(MediaError::InvalidVideo(format!(
                "NAL length size {} (expected 1, 2 or 4)",
                self.length_size
            ))));
        }
        if self.data.len() < self.length_size {
            self.failed = true;
            return Some(Err(MediaError::InvalidVideo(
                "buffer ends inside a NAL length prefix".to_owned(),
            )));
        }
        let (prefix, rest) = self.data.split_at(self.length_size);
        let len = prefix
            .iter()
            .fold(0usize, |acc, &b| (acc << 8) | usize::from(b));
        if len == 0 || len > rest.len() {
            self.failed = true;
            return Some(Err(MediaError::InvalidVideo(format!(
                "NAL length {len} with {} bytes left",
                rest.len()
            ))));
        }
        let (nal, tail) = rest.split_at(len);
        self.data = tail;
        Some(Ok(nal))
    }
}

/// Checks that `data` is a well-formed length-prefixed access unit; returns its NAL count.
pub fn validate_length_prefixed(data: &[u8], length_size: u8) -> Result<usize, MediaError> {
    let mut count = 0;
    for nal in length_prefixed(data, length_size) {
        nal?;
        count += 1;
    }
    if count == 0 {
        return Err(MediaError::InvalidVideo("empty access unit".to_owned()));
    }
    Ok(count)
}

/// Concatenates NAL units with 4-byte big-endian length prefixes.
pub fn to_length_prefixed<'a>(nals: impl IntoIterator<Item = &'a [u8]>) -> Vec<u8> {
    let mut out = Vec::new();
    for nal in nals {
        // A NAL unit over 4 GiB cannot occur in memory-sized input; saturate.
        let len = u32::try_from(nal.len()).unwrap_or(u32::MAX);
        out.extend_from_slice(&len.to_be_bytes());
        out.extend_from_slice(nal);
    }
    out
}

/// Iterates over the NAL units of an Annex-B byte stream (`00 00 01` or `00 00 00 01`
/// start codes). Bytes before the first start code and trailing zero bytes are dropped.
pub fn annexb(data: &[u8]) -> AnnexB<'_> {
    let start = find_start_code(data, 0).map_or(data.len(), |(_, end)| end);
    AnnexB { data, pos: start }
}

/// Iterator returned by [`annexb`].
#[derive(Debug, Clone)]
pub struct AnnexB<'a> {
    data: &'a [u8],
    pos: usize,
}

impl<'a> Iterator for AnnexB<'a> {
    type Item = &'a [u8];

    fn next(&mut self) -> Option<&'a [u8]> {
        while self.pos < self.data.len() {
            let (nal_end, next) =
                find_start_code(self.data, self.pos).unwrap_or((self.data.len(), self.data.len()));
            let mut nal = &self.data[self.pos..nal_end];
            self.pos = next;
            while let [rest @ .., 0] = nal {
                nal = rest;
            }
            if !nal.is_empty() {
                return Some(nal);
            }
        }
        None
    }
}

/// Finds the next `00 00 01` at or after `from`; returns (start of the code, first byte after).
fn find_start_code(data: &[u8], from: usize) -> Option<(usize, usize)> {
    let tail = data.get(from..)?;
    tail.windows(3)
        .position(|w| w == [0, 0, 1])
        .map(|i| (from + i, from + i + 3))
}

/// Removes emulation prevention bytes (`00 00 03` becomes `00 00`) to get the RBSP.
pub fn unescape_rbsp(nal: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(nal.len());
    let mut zeros = 0;
    for &byte in nal {
        if zeros >= 2 && byte == 3 {
            zeros = 0;
            continue;
        }
        zeros = if byte == 0 { zeros + 1 } else { 0 };
        out.push(byte);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn length_prefixed_iteration() {
        let data = [0, 0, 0, 2, 0x65, 0xAA, 0, 0, 0, 1, 0x41];
        let nals: Vec<&[u8]> = length_prefixed(&data, 4).map(Result::unwrap).collect();
        assert_eq!(nals, [&[0x65, 0xAA][..], &[0x41][..]]);
        assert_eq!(validate_length_prefixed(&data, 4).unwrap(), 2);
        assert_eq!(validate_length_prefixed(&[0, 2, 0x41, 0x01], 2).unwrap(), 1);
        assert_eq!(validate_length_prefixed(&[1, 0x41], 1).unwrap(), 1);

        assert!(validate_length_prefixed(&[0, 0, 0, 5, 0x65], 4).is_err());
        assert!(validate_length_prefixed(&[0, 0, 0], 4).is_err());
        assert!(validate_length_prefixed(&[0, 0, 0, 0], 4).is_err());
        assert!(validate_length_prefixed(&[], 4).is_err());
        assert!(validate_length_prefixed(&[0, 0, 1, 0x65], 3).is_err());
        // The iterator stops after the first error.
        let mut it = length_prefixed(&[0, 0, 0, 9, 1], 4);
        assert!(it.next().unwrap().is_err());
        assert!(it.next().is_none());
        // Round trip.
        assert_eq!(to_length_prefixed(nals), data);
    }

    #[test]
    fn annexb_splitting() {
        let data = [
            0xFF, // garbage before the first start code
            0, 0, 0, 1, 0x67, 0x42, 0, // NAL with a trailing zero byte
            0, 0, 1, 0x68, 0xCE, // after a 3-byte start code
            0, 0, 0, 1, 0x65, 0x88, 0x84, // after a 4-byte start code
            0, 0, 1, // empty NAL at the end
        ];
        let nals: Vec<&[u8]> = annexb(&data).collect();
        assert_eq!(
            nals,
            [
                &[0x67, 0x42][..],
                &[0x68, 0xCE][..],
                &[0x65, 0x88, 0x84][..]
            ]
        );
        assert_eq!(annexb(&[1, 2, 3]).count(), 0);
        assert_eq!(annexb(&[]).count(), 0);
    }

    #[test]
    fn rbsp_unescaping() {
        assert_eq!(
            unescape_rbsp(&[0x42, 0, 0, 3, 0, 0, 3, 1, 0, 3]),
            [0x42, 0, 0, 0, 0, 1, 0, 3]
        );
        assert_eq!(unescape_rbsp(&[0, 0, 3, 3]), [0, 0, 3]);
    }
}
