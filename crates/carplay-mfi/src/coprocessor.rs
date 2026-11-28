use std::fmt;

use p256::ecdsa::Signature;
use p256::ecdsa::signature::hazmat::PrehashSigner;
use sha2::{Digest, Sha256};

use crate::{Error, Identity};

/// The operations an MFi authentication coprocessor offers to the protocol layers.
///
/// Implemented in software by [`SoftwareCoprocessor`]; a driver for a physical chip on I²C
/// could implement it too.
pub trait Coprocessor: Send + Sync + fmt::Debug {
    /// The accessory certificate, byte-for-byte as the coprocessor stores it.
    fn certificate(&self) -> &[u8];

    /// Signs a challenge digest and returns the signature as the coprocessor emits it.
    ///
    /// For a generation-3 coprocessor the challenge is a 32-byte digest that is signed as-is
    /// (no further hashing) with ECDSA P-256, and the signature is the 64-byte `r || s`
    /// concatenation. Callers that need a signature over arbitrary data hash it first, as
    /// they would before handing it to a real chip.
    fn sign_digest(&self, digest: &[u8]) -> Result<Vec<u8>, Error>;
}

/// A generation-3 (ECDSA P-256) coprocessor backed by an [`Identity`] held in memory.
#[derive(Debug)]
pub struct SoftwareCoprocessor {
    identity: Identity,
}

/// Length of a generation-3 challenge digest.
pub const DIGEST_LEN: usize = 32;

impl SoftwareCoprocessor {
    /// Wraps an identity.
    pub fn new(identity: Identity) -> Self {
        Self { identity }
    }

    /// The identity this coprocessor signs with.
    pub fn identity(&self) -> &Identity {
        &self.identity
    }

    /// Convenience: SHA-256 `data`, then sign the digest. Matches what callers of a real chip
    /// do when they need a signature over a message longer than one digest.
    pub fn sign_message(&self, data: &[u8]) -> Result<Vec<u8>, Error> {
        self.sign_digest(&Sha256::digest(data))
    }
}

impl Coprocessor for SoftwareCoprocessor {
    fn certificate(&self) -> &[u8] {
        self.identity.certificate_pkcs7()
    }

    fn sign_digest(&self, digest: &[u8]) -> Result<Vec<u8>, Error> {
        if digest.len() != DIGEST_LEN {
            return Err(Error::ChallengeLength {
                expected: DIGEST_LEN,
                actual: digest.len(),
            });
        }
        let signature: Signature = self
            .identity
            .signing_key()
            .sign_prehash(digest)
            .map_err(|e| Error::Signing(e.to_string()))?;
        Ok(signature.to_bytes().to_vec())
    }
}

#[cfg(test)]
mod tests {
    use p256::ecdsa::signature::hazmat::PrehashVerifier;

    use super::*;
    use crate::testing;

    #[test]
    fn signature_verifies_against_certificate_key() {
        let coprocessor = testing::coprocessor();
        let digest = [0xA5u8; 32];
        let raw = coprocessor.sign_digest(&digest).expect("signs");
        assert_eq!(raw.len(), 64);
        let signature = Signature::from_slice(&raw).expect("r||s");
        coprocessor
            .identity()
            .verifying_key()
            .verify_prehash(&digest, &signature)
            .expect("verifies");
    }

    #[test]
    fn signatures_are_deterministic() {
        // RFC 6979 nonces: same digest, same key, same signature.
        let coprocessor = testing::coprocessor();
        let a = coprocessor.sign_digest(&[1u8; 32]).expect("signs");
        let b = coprocessor.sign_digest(&[1u8; 32]).expect("signs");
        assert_eq!(a, b);
    }

    #[test]
    fn sign_message_hashes_first() {
        let coprocessor = testing::coprocessor();
        let message = b"pair-setup challenge material";
        let raw = coprocessor.sign_message(message).expect("signs");
        let signature = Signature::from_slice(&raw).expect("r||s");
        coprocessor
            .identity()
            .verifying_key()
            .verify_prehash(&Sha256::digest(message), &signature)
            .expect("verifies");
    }

    #[test]
    fn rejects_wrong_digest_length() {
        let err = testing::coprocessor().sign_digest(&[0u8; 20]).unwrap_err();
        assert!(matches!(
            err,
            Error::ChallengeLength {
                expected: 32,
                actual: 20
            }
        ));
    }

    #[test]
    fn certificate_is_pkcs7_blob() {
        assert_eq!(
            testing::coprocessor().certificate(),
            testing::CERTIFICATE_PKCS7
        );
    }
}
