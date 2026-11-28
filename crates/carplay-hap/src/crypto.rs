//! Small cryptographic helpers shared by the pairing and channel code.
//!
//! ChaCha20-Poly1305 is ring's: its assembly (from BoringSSL) runs ChaCha20 and Poly1305
//! with NEON on 32- and 64-bit ARM and with SSE4.1 or AVX2 on x86_64, which on ARM decrypts
//! screen frames 2.5 to 3 times as fast as RustCrypto's `chacha20poly1305` did
//! (`crates/carplay-airplay/examples/aead_load.rs`).

use hkdf::Hkdf;
use ring::aead::{Aad, CHACHA20_POLY1305, LessSafeKey, Nonce, Tag, UnboundKey};
use sha2::Sha512;
use zeroize::Zeroizing;

/// ChaCha20-Poly1305 authentication tag length.
pub const TAG_LEN: usize = 16;

/// Authenticated decryption failed: wrong key, nonce, or tampered data.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[error("authenticated decryption failed")]
pub struct DecryptError;

/// HKDF-SHA512 producing `N` bytes.
pub fn hkdf_sha512<const N: usize>(ikm: &[u8], salt: &[u8], info: &[u8]) -> Zeroizing<[u8; N]> {
    let mut out = Zeroizing::new([0u8; N]);
    // `expand` only fails when N > 255 * 64, impossible for the sizes used here.
    let _ = Hkdf::<Sha512>::new(Some(salt), ikm).expand(info, out.as_mut());
    out
}

/// Builds a 12-byte nonce from an 8-byte pairing message label such as `b"PS-Msg05"`.
pub fn label_nonce(label: &[u8; 8]) -> [u8; 12] {
    let mut nonce = [0u8; 12];
    nonce[4..].copy_from_slice(label);
    nonce
}

/// Builds a 12-byte nonce from a 64-bit little-endian counter.
pub fn counter_nonce(counter: u64) -> [u8; 12] {
    let mut nonce = [0u8; 12];
    nonce[4..].copy_from_slice(&counter.to_le_bytes());
    nonce
}

/// The ChaCha20-Poly1305 key. ring refuses only a key of the wrong length, which the type
/// rules out.
///
/// ring zeroizes neither this copy of the key nor the Poly1305 key it derives for each
/// message: both stay on the stack after the call until overwritten, where RustCrypto's
/// `chacha20poly1305` zeroized its copies on drop.
fn aead_key(key: &[u8; 32]) -> Option<LessSafeKey> {
    UnboundKey::new(&CHACHA20_POLY1305, key)
        .ok()
        .map(LessSafeKey::new)
}

/// Encrypts `plaintext`, returning ciphertext with the tag appended.
pub fn seal(key: &[u8; 32], nonce: &[u8; 12], aad: &[u8], plaintext: &[u8]) -> Vec<u8> {
    let mut sealed = Vec::with_capacity(plaintext.len() + TAG_LEN);
    seal_append(key, nonce, aad, plaintext, &mut sealed);
    sealed
}

/// Encrypts `plaintext` onto the end of `out`, the tag after it: [`seal`] without a buffer
/// of its own, for framing that puts a header first.
pub fn seal_append(
    key: &[u8; 32],
    nonce: &[u8; 12],
    aad: &[u8],
    plaintext: &[u8],
    out: &mut Vec<u8>,
) {
    let start = out.len();
    out.extend_from_slice(plaintext);
    let tag = aead_key(key).and_then(|key| {
        key.seal_in_place_separate_tag(
            Nonce::assume_unique_for_key(*nonce),
            Aad::from(aad),
            &mut out[start..],
        )
        .ok()
    });
    match tag {
        Some(tag) => out.extend_from_slice(tag.as_ref()),
        // Encryption cannot fail for in-memory buffers below the 256 GiB AEAD limit; if it
        // did, nothing would be appended.
        None => out.truncate(start),
    }
}

/// Decrypts and authenticates ciphertext with the tag appended.
pub fn open(
    key: &[u8; 32],
    nonce: &[u8; 12],
    aad: &[u8],
    ciphertext: &[u8],
) -> Result<Vec<u8>, DecryptError> {
    let len = ciphertext.len().checked_sub(TAG_LEN).ok_or(DecryptError)?;
    let (sealed, tag) = ciphertext.split_at(len);
    let tag = Tag::try_from(tag).map_err(|_| DecryptError)?;
    // Exactly the plaintext's length, so `Bytes::from` takes it without allocating again.
    let mut plaintext = sealed.to_vec();
    aead_key(key)
        .ok_or(DecryptError)?
        .open_in_place_separate_tag(
            Nonce::assume_unique_for_key(*nonce),
            Aad::from(aad),
            tag,
            &mut plaintext,
            0..,
        )
        .map_err(|_| DecryptError)?;
    Ok(plaintext)
}

/// Decrypts and authenticates `in_out`, ciphertext with the tag appended, where it lies:
/// returns the plaintext, the first `in_out.len() - TAG_LEN` bytes. After a failure the
/// contents of `in_out` are unspecified.
pub fn open_in_place<'a>(
    key: &[u8; 32],
    nonce: &[u8; 12],
    aad: &[u8],
    in_out: &'a mut [u8],
) -> Result<&'a mut [u8], DecryptError> {
    aead_key(key)
        .ok_or(DecryptError)?
        .open_in_place(Nonce::assume_unique_for_key(*nonce), Aad::from(aad), in_out)
        .map_err(|_| DecryptError)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn seal_open_round_trip_and_tamper_detection() {
        // The AEAD itself is checked against RFC 8439 and RustCrypto below; this checks our
        // wrapper: tag placement, AAD binding, and failure on tampering.
        let key = [0x42u8; 32];
        let nonce = label_nonce(b"PS-Msg05");
        let sealed = seal(&key, &nonce, b"aad", b"pairing payload");
        assert_eq!(sealed.len(), b"pairing payload".len() + TAG_LEN);
        assert_eq!(
            open(&key, &nonce, b"aad", &sealed).unwrap(),
            b"pairing payload"
        );
        assert_eq!(open(&key, &nonce, b"other", &sealed), Err(DecryptError));
        assert_eq!(
            open(&key, &label_nonce(b"PS-Msg06"), b"aad", &sealed),
            Err(DecryptError)
        );
        let mut tampered = sealed.clone();
        tampered[0] ^= 1;
        assert_eq!(open(&key, &nonce, b"aad", &tampered), Err(DecryptError));
    }

    /// HKDF-SHA512 with the RFC 5869 test case 1 inputs; expected output cross-checked
    /// against an independent HMAC-based implementation.
    #[test]
    fn hkdf_sha512_known_answer() {
        let ikm = [0x0bu8; 22];
        let salt = hex::decode("000102030405060708090a0b0c").unwrap();
        let info = hex::decode("f0f1f2f3f4f5f6f7f8f9").unwrap();
        let okm = hkdf_sha512::<42>(&ikm, &salt, &info);
        assert_eq!(
            hex::encode(okm.as_ref()),
            "832390086cda71fb47625bb5ceb168e4c8e26a1a16ed34d9fc7fe92c1481579338da362cb8d9f925d7cb"
        );
    }

    #[test]
    fn in_place_forms_match_seal_and_open() {
        let key = [7u8; 32];
        let nonce = counter_nonce(9);
        let sealed = seal(&key, &nonce, b"aad", b"frame bytes");
        let mut framed = b"header".to_vec();
        seal_append(&key, &nonce, b"aad", b"frame bytes", &mut framed);
        assert_eq!(&framed[..6], b"header");
        assert_eq!(&framed[6..], &sealed[..]);
        let mut in_out = sealed.clone();
        assert_eq!(
            open_in_place(&key, &nonce, b"aad", &mut in_out).unwrap(),
            b"frame bytes"
        );
        let mut tampered = sealed;
        tampered[3] ^= 1;
        assert_eq!(
            open_in_place(&key, &nonce, b"aad", &mut tampered),
            Err(DecryptError)
        );
        assert_eq!(
            open(&key, &nonce, b"", &[0; TAG_LEN - 1]),
            Err(DecryptError)
        );
        assert_eq!(
            open_in_place(&key, &nonce, b"", &mut [0; TAG_LEN - 1]),
            Err(DecryptError)
        );
    }

    /// Sealed messages at the lengths where implementations change code paths (one block,
    /// several, the 1024-byte channel block, a 1408-byte audio packet, a 100 KB frame) and
    /// with AAD lengths from none to a screen header: the SHA-256 of them all, computed with
    /// RustCrypto's chacha20poly1305 0.10, an independent implementation.
    #[test]
    fn seal_matches_an_independent_implementation_at_every_length() {
        use sha2::Digest as _;
        let key: [u8; 32] = std::array::from_fn(|i| u8::try_from(i).unwrap() ^ 0xa5);
        let lengths = [
            0, 1, 15, 16, 17, 63, 64, 65, 127, 128, 129, 191, 192, 255, 256, 257, 383, 384, 511,
            512, 513, 767, 768, 1023, 1024, 1025, 1408, 4113, 100_000,
        ];
        let aad_lengths = [0, 2, 8, 13, 16, 17, 128];
        let mut digest = sha2::Sha256::new();
        for (n, len) in lengths.into_iter().enumerate() {
            let plain: Vec<u8> = (0..len)
                .map(|i| ((i * 31 + n) % 251).to_le_bytes()[0])
                .collect();
            let aad: Vec<u8> = (0..aad_lengths[n % aad_lengths.len()])
                .map(|i| (i + n).to_le_bytes()[0])
                .collect();
            let nonce = counter_nonce(u64::try_from(n).unwrap() << 40 | 3);
            let sealed = seal(&key, &nonce, &aad, &plain);
            assert_eq!(sealed.len(), len + TAG_LEN);
            assert_eq!(
                open(&key, &nonce, &aad, &sealed).unwrap(),
                plain,
                "length {len}"
            );
            digest.update(&sealed);
        }
        assert_eq!(
            hex::encode(digest.finalize()),
            "34a7d03ffe4fc68f33b1e6b0f403cc0bd8c14dd64481e0979eef71f4aff99e4e"
        );
    }

    /// RFC 8439 2.8.2.
    #[test]
    fn rfc8439_known_answer() {
        let key: [u8; 32] = std::array::from_fn(|i| 0x80 + u8::try_from(i).unwrap());
        let nonce = hex::decode("070000004041424344454647").unwrap();
        let nonce: [u8; 12] = nonce.try_into().unwrap();
        let aad = hex::decode("50515253c0c1c2c3c4c5c6c7").unwrap();
        let plain: &[u8] = b"Ladies and Gentlemen of the class of '99: If I could offer you only \
            one tip for the future, sunscreen would be it.";
        let sealed = concat!(
            "d31a8d34648e60db7b86afbc53ef7ec2a4aded51296e08fea9e2b5a736ee62d6",
            "3dbea45e8ca9671282fafb69da92728b1a71de0a9e060b2905d6a5b67ecd3b36",
            "92ddbd7f2d778b8c9803aee328091b58fab324e4fad675945585808b4831d7bc",
            "3ff4def08e4b7a9de576d26586cec64b6116",
            // tag
            "1ae10b594f09e26a7e902ecbd0600691",
        );
        assert_eq!(hex::encode(seal(&key, &nonce, &aad, plain)), sealed);
        assert_eq!(
            open(&key, &nonce, &aad, &hex::decode(sealed).unwrap()).unwrap(),
            plain
        );
    }

    #[test]
    fn nonces_have_expected_layout() {
        assert_eq!(&label_nonce(b"PV-Msg02")[..4], &[0, 0, 0, 0]);
        assert_eq!(&label_nonce(b"PV-Msg02")[4..], b"PV-Msg02");
        assert_eq!(counter_nonce(1), [0, 0, 0, 0, 1, 0, 0, 0, 0, 0, 0, 0]);
    }
}
