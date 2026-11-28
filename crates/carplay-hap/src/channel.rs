//! Encrypted framing for a byte stream after pair-verify (the HAP/AirPlay "secure session").
//!
//! Plaintext is cut into blocks of at most 1024 bytes. Each block travels as
//!
//! ```text
//! length(2, little-endian) | ChaCha20-Poly1305(ciphertext) | tag(16)
//! ```
//!
//! where the length bytes are the AEAD's associated data and the nonce is a 64-bit
//! little-endian counter (starting at zero, one per block, per direction) prefixed by four
//! zero bytes. Each direction has its own key.

use bytes::{Buf, BytesMut};
use zeroize::Zeroizing;

use crate::crypto::{self, DecryptError, TAG_LEN, counter_nonce};

/// Largest plaintext block.
pub const MAX_BLOCK_LEN: usize = 1024;

/// Encrypts outgoing data for one direction of a channel.
pub struct Encryptor {
    key: Zeroizing<[u8; 32]>,
    counter: u64,
}

impl Encryptor {
    /// Creates an encryptor with a 32-byte key.
    pub fn new(key: [u8; 32]) -> Self {
        Self {
            key: Zeroizing::new(key),
            counter: 0,
        }
    }

    /// Encrypts `plaintext` into one or more framed blocks.
    pub fn encrypt(&mut self, plaintext: &[u8]) -> Vec<u8> {
        let mut out = Vec::with_capacity(
            plaintext.len() + plaintext.len().div_ceil(MAX_BLOCK_LEN) * (2 + TAG_LEN),
        );
        for block in plaintext.chunks(MAX_BLOCK_LEN) {
            // Blocks are at most 1024 bytes, so the length always fits in 16 bits.
            let aad = u16::try_from(block.len()).unwrap_or(u16::MAX).to_le_bytes();
            out.extend_from_slice(&aad);
            crypto::seal_append(
                &self.key,
                &counter_nonce(self.counter),
                &aad,
                block,
                &mut out,
            );
            self.counter += 1;
        }
        out
    }
}

impl std::fmt::Debug for Encryptor {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Encryptor")
            .field("counter", &self.counter)
            .finish_non_exhaustive()
    }
}

/// Decrypts incoming framed data for one direction of a channel.
pub struct Decryptor {
    key: Zeroizing<[u8; 32]>,
    counter: u64,
    buffer: BytesMut,
    max_block_len: usize,
}

impl Decryptor {
    /// Creates a decryptor with a 32-byte key, for blocks of at most [`MAX_BLOCK_LEN`].
    pub fn new(key: [u8; 32]) -> Self {
        Self::with_max_block_len(key, MAX_BLOCK_LEN)
    }

    /// Creates a decryptor that accepts blocks up to `max` bytes (at most 65535, what the
    /// length field holds). A data stream's sender is not held to [`MAX_BLOCK_LEN`]: an
    /// iPhone on iOS 27 sends larger blocks on the iAP2 tunnel. The length is the AEAD's
    /// associated data, so a larger limit costs only buffer space.
    pub fn with_max_block_len(key: [u8; 32], max: usize) -> Self {
        Self {
            key: Zeroizing::new(key),
            counter: 0,
            buffer: BytesMut::new(),
            max_block_len: max.min(usize::from(u16::MAX)),
        }
    }

    /// The length field of the next buffered block, for diagnostics.
    pub fn next_block_len(&self) -> Option<usize> {
        (self.buffer.len() >= 2)
            .then(|| usize::from(u16::from_le_bytes([self.buffer[0], self.buffer[1]])))
    }

    /// Appends received ciphertext.
    pub fn extend(&mut self, data: &[u8]) {
        self.buffer.extend_from_slice(data);
    }

    /// Decrypts every complete block buffered so far and returns the plaintext.
    ///
    /// A failure is fatal for the channel: the counter can no longer be trusted.
    pub fn decrypt_available(&mut self) -> Result<Vec<u8>, DecryptError> {
        let mut plaintext = Vec::new();
        loop {
            if self.buffer.len() < 2 {
                return Ok(plaintext);
            }
            let len = usize::from(u16::from_le_bytes([self.buffer[0], self.buffer[1]]));
            if len > self.max_block_len {
                return Err(DecryptError);
            }
            if self.buffer.len() < 2 + len + TAG_LEN {
                return Ok(plaintext);
            }
            let aad = [self.buffer[0], self.buffer[1]];
            let block = crypto::open_in_place(
                &self.key,
                &counter_nonce(self.counter),
                &aad,
                &mut self.buffer[2..2 + len + TAG_LEN],
            )?;
            plaintext.extend_from_slice(block);
            self.counter += 1;
            self.buffer.advance(2 + len + TAG_LEN);
        }
    }
}

impl std::fmt::Debug for Decryptor {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Decryptor")
            .field("counter", &self.counter)
            .field("buffered", &self.buffer.len())
            .finish_non_exhaustive()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trips_across_block_boundaries_and_partial_reads() {
        let key = [9u8; 32];
        let mut tx = Encryptor::new(key);
        let mut rx = Decryptor::new(key);
        let message: Vec<u8> = (0..3000u32).map(|i| (i * 7).to_le_bytes()[0]).collect();
        let wire = tx.encrypt(&message);
        // 1024 + 1024 + 952 bytes -> three blocks.
        assert_eq!(wire.len(), 3000 + 3 * (2 + TAG_LEN));
        let mut received = Vec::new();
        for piece in wire.chunks(37) {
            rx.extend(piece);
            received.extend(rx.decrypt_available().unwrap());
        }
        assert_eq!(received, message);
    }

    #[test]
    fn first_block_layout() {
        let mut tx = Encryptor::new([1u8; 32]);
        let wire = tx.encrypt(b"GET /info RTSP/1.0\r\n\r\n");
        assert_eq!(&wire[..2], &[22, 0]);
        assert_eq!(wire.len(), 2 + 22 + TAG_LEN);
        let expected = crypto::seal(
            &[1u8; 32],
            &counter_nonce(0),
            &[22, 0],
            b"GET /info RTSP/1.0\r\n\r\n",
        );
        assert_eq!(&wire[2..], &expected[..]);
    }

    #[test]
    fn wrong_key_or_tampering_fails() {
        let mut tx = Encryptor::new([1u8; 32]);
        let wire = tx.encrypt(b"hello");
        let mut rx = Decryptor::new([2u8; 32]);
        rx.extend(&wire);
        assert_eq!(rx.decrypt_available(), Err(DecryptError));

        let mut tampered = wire.clone();
        tampered[3] ^= 0x80;
        let mut rx = Decryptor::new([1u8; 32]);
        rx.extend(&tampered);
        assert_eq!(rx.decrypt_available(), Err(DecryptError));
    }

    #[test]
    fn a_data_stream_decryptor_takes_blocks_past_1024_bytes() {
        let key = [3u8; 32];
        let block: Vec<u8> = (0..5000u32).map(|i| (i * 13).to_le_bytes()[0]).collect();
        let aad = u16::try_from(block.len()).unwrap().to_le_bytes();
        let mut wire = aad.to_vec();
        wire.extend(crypto::seal(&key, &counter_nonce(0), &aad, &block));
        let mut strict = Decryptor::new(key);
        strict.extend(&wire);
        assert_eq!(strict.decrypt_available(), Err(DecryptError));
        let mut rx = Decryptor::with_max_block_len(key, usize::MAX);
        for piece in wire.chunks(1500) {
            rx.extend(piece);
            let got = rx.decrypt_available().unwrap();
            if !got.is_empty() {
                assert_eq!(got, block);
            }
        }
    }

    /// A block of exactly [`MAX_BLOCK_LEN`] and an empty block (which this end never sends)
    /// open. A block that fails is left as it was: not consumed, the counter not moved on,
    /// its length still readable, and the bytes the failed open zeroed are not taken for
    /// plaintext when asked again.
    #[test]
    fn edge_blocks_and_a_failed_block() {
        let key = [5u8; 32];
        let full = vec![0x3C; MAX_BLOCK_LEN];
        let wire = Encryptor::new(key).encrypt(&full);
        assert_eq!(wire.len(), 2 + MAX_BLOCK_LEN + TAG_LEN);
        let mut rx = Decryptor::new(key);
        rx.extend(&wire);
        assert_eq!(rx.decrypt_available().unwrap(), full);

        let mut empty = vec![0, 0];
        empty.extend(crypto::seal(&key, &counter_nonce(1), &[0, 0], b""));
        rx.extend(&empty);
        assert_eq!(rx.decrypt_available().unwrap(), b"");

        let mut tampered = vec![5, 0];
        tampered.extend(crypto::seal(&key, &counter_nonce(2), &[5, 0], b"hello"));
        tampered[2] ^= 1;
        rx.extend(&tampered);
        for _ in 0..2 {
            assert_eq!(rx.decrypt_available(), Err(DecryptError));
            assert_eq!(rx.next_block_len(), Some(5));
            assert_eq!(
                format!("{rx:?}"),
                "Decryptor { counter: 2, buffered: 23, .. }"
            );
        }
    }

    #[test]
    fn oversized_length_is_rejected() {
        let mut rx = Decryptor::new([1u8; 32]);
        rx.extend(&[0x01, 0x08]); // 2049 > 1024
        assert_eq!(rx.decrypt_available(), Err(DecryptError));
    }
}
