//! MFi-SAP (`POST /auth-setup`): the receiver proves it holds an Apple-issued MFi identity.
//!
//! ```text
//! request  = type(1) = 0x01 | sender X25519 public key(32)
//! response = AccPub(32) | certLen(u32 BE) | certificate | sigLen(u32 BE) | encSig
//!
//! shared = X25519(acc_sk, SenderPub)
//! sig    = Coprocessor.sign_digest(SHA-256(AccPub | SenderPub))      (gen 3: 64-byte r||s)
//! encSig = AES-128-CTR(key = SHA-1("AES-KEY" | shared)[..16],
//!                      iv  = SHA-1("AES-IV"  | shared)[..16], sig)
//! ```
//! The certificate is the coprocessor's PKCS#7 blob, verbatim.

use aes::Aes128;
use carplay_mfi::Coprocessor;
use ctr::cipher::{KeyIvInit, StreamCipher};
use rand_core::CryptoRngCore;
use sha1::Sha1;
use sha2::{Digest, Sha256};
use x25519_dalek::{EphemeralSecret, PublicKey};
use zeroize::Zeroizing;

type Aes128Ctr = ctr::Ctr128BE<Aes128>;

/// The only request type iPhones send (unencrypted SAP).
pub const REQUEST_TYPE_PLAIN: u8 = 0x01;
/// Request length.
pub const REQUEST_LEN: usize = 33;

/// Errors handling `/auth-setup`.
#[derive(Debug, thiserror::Error)]
pub enum MfiSapError {
    /// The request is not 33 bytes or uses an unsupported type.
    #[error("unsupported auth-setup request (type {kind:#04x}, {len} bytes)")]
    BadRequest {
        /// First byte of the request.
        kind: u8,
        /// Request length.
        len: usize,
    },
    /// The sender's key yields an all-zero shared secret.
    #[error("sender sent a low-order public key")]
    WeakKey,
    /// The coprocessor failed to sign.
    #[error("MFi coprocessor: {0}")]
    Coprocessor(#[from] carplay_mfi::Error),
    /// The response is malformed (client side).
    #[error("malformed auth-setup response")]
    BadResponse,
}

fn aes_params(shared: &[u8; 32]) -> (Zeroizing<[u8; 16]>, Zeroizing<[u8; 16]>) {
    let derive = |label: &[u8]| {
        let digest = Sha1::new()
            .chain_update(label)
            .chain_update(shared)
            .finalize();
        let mut out = Zeroizing::new([0u8; 16]);
        out.copy_from_slice(&digest[..16]);
        out
    };
    (derive(b"AES-KEY"), derive(b"AES-IV"))
}

fn apply_ctr(shared: &[u8; 32], data: &mut [u8]) {
    let (key, iv) = aes_params(shared);
    Aes128Ctr::new(key.as_ref().into(), iv.as_ref().into()).apply_keystream(data);
}

/// Handles an `/auth-setup` request body and returns the response body.
pub fn respond(
    request: &[u8],
    coprocessor: &dyn Coprocessor,
    rng: &mut impl CryptoRngCore,
) -> Result<Vec<u8>, MfiSapError> {
    let (kind, sender) = match request {
        [kind, sender @ ..] if request.len() == REQUEST_LEN && *kind == REQUEST_TYPE_PLAIN => {
            (*kind, sender)
        }
        _ => {
            return Err(MfiSapError::BadRequest {
                kind: request.first().copied().unwrap_or(0),
                len: request.len(),
            });
        }
    };
    debug_assert_eq!(kind, REQUEST_TYPE_PLAIN);
    let sender_public: [u8; 32] = sender.try_into().map_err(|_| MfiSapError::BadRequest {
        kind,
        len: request.len(),
    })?;

    let secret = EphemeralSecret::random_from_rng(rng);
    let accessory_public = PublicKey::from(&secret).to_bytes();
    let shared = secret.diffie_hellman(&PublicKey::from(sender_public));
    if !shared.was_contributory() {
        return Err(MfiSapError::WeakKey);
    }
    let shared = Zeroizing::new(shared.to_bytes());

    let digest = Sha256::new()
        .chain_update(accessory_public)
        .chain_update(sender_public)
        .finalize();
    let mut signature = coprocessor.sign_digest(&digest)?;
    apply_ctr(&shared, &mut signature);

    let certificate = coprocessor.certificate();
    let mut response = Vec::with_capacity(32 + 4 + certificate.len() + 4 + signature.len());
    response.extend_from_slice(&accessory_public);
    response.extend_from_slice(&len_u32(certificate.len()).to_be_bytes());
    response.extend_from_slice(certificate);
    response.extend_from_slice(&len_u32(signature.len()).to_be_bytes());
    response.extend_from_slice(&signature);
    Ok(response)
}

fn len_u32(len: usize) -> u32 {
    // Certificates and signatures are at most a few KiB.
    u32::try_from(len).unwrap_or(u32::MAX)
}

/// The parts of an `/auth-setup` response, as seen by the sender (simulator side).
#[derive(Debug)]
pub struct AuthSetupProof {
    /// The certificate blob.
    pub certificate: Vec<u8>,
    /// The decrypted coprocessor signature.
    pub signature: Vec<u8>,
    /// The digest that was signed: `SHA-256(AccPub | SenderPub)`.
    pub signed_digest: [u8; 32],
}

/// Sender side of MFi-SAP, used by the simulator to check the receiver's proof.
#[derive(Debug)]
pub struct AuthSetupClient {
    secret: Zeroizing<[u8; 32]>,
    public: [u8; 32],
}

impl AuthSetupClient {
    /// Creates a client with a fresh ephemeral key.
    pub fn new(rng: &mut impl CryptoRngCore) -> Self {
        let mut secret = Zeroizing::new([0u8; 32]);
        rng.fill_bytes(secret.as_mut());
        let public = PublicKey::from(&x25519_dalek::StaticSecret::from(*secret)).to_bytes();
        Self { secret, public }
    }

    /// The request body.
    pub fn request(&self) -> Vec<u8> {
        let mut request = Vec::with_capacity(REQUEST_LEN);
        request.push(REQUEST_TYPE_PLAIN);
        request.extend_from_slice(&self.public);
        request
    }

    /// Parses a response and decrypts the signature.
    pub fn read_response(&self, response: &[u8]) -> Result<AuthSetupProof, MfiSapError> {
        let mut rest = response;
        let mut take = |n: usize| -> Result<&[u8], MfiSapError> {
            if rest.len() < n {
                return Err(MfiSapError::BadResponse);
            }
            let (head, tail) = rest.split_at(n);
            rest = tail;
            Ok(head)
        };
        let accessory_public: [u8; 32] =
            take(32)?.try_into().map_err(|_| MfiSapError::BadResponse)?;
        let cert_len = read_len(take(4)?)?;
        let certificate = take(cert_len)?.to_vec();
        let sig_len = read_len(take(4)?)?;
        let mut signature = take(sig_len)?.to_vec();
        if !rest.is_empty() {
            return Err(MfiSapError::BadResponse);
        }
        let secret = x25519_dalek::StaticSecret::from(*self.secret);
        let shared = secret.diffie_hellman(&PublicKey::from(accessory_public));
        if !shared.was_contributory() {
            return Err(MfiSapError::WeakKey);
        }
        apply_ctr(&shared.to_bytes(), &mut signature);
        let signed_digest = Sha256::new()
            .chain_update(accessory_public)
            .chain_update(self.public)
            .finalize()
            .into();
        Ok(AuthSetupProof {
            certificate,
            signature,
            signed_digest,
        })
    }
}

fn read_len(bytes: &[u8]) -> Result<usize, MfiSapError> {
    let raw: [u8; 4] = bytes.try_into().map_err(|_| MfiSapError::BadResponse)?;
    usize::try_from(u32::from_be_bytes(raw)).map_err(|_| MfiSapError::BadResponse)
}

#[cfg(test)]
mod tests {
    use carplay_mfi::testing;
    use p256::ecdsa::Signature;
    use p256::ecdsa::signature::hazmat::PrehashVerifier;

    use super::*;

    #[test]
    fn aes_parameters_match_reference() {
        // Shared secret from RFC 7748 section 6.1; expected values computed independently.
        let shared: [u8; 32] =
            hex::decode("4a5d9d5ba4ce2de1728e3bf480350f25e07e21c947d19e3376f09b3c1e161742")
                .unwrap()
                .try_into()
                .unwrap();
        let (key, iv) = aes_params(&shared);
        assert_eq!(
            hex::encode(key.as_ref()),
            "70fd622a3669c015dbc3789d1ec001c3"
        );
        assert_eq!(hex::encode(iv.as_ref()), "ef33b5d2bf3e77a668b3a7a11214132e");
    }

    #[test]
    fn aes_ctr_matches_nist_vector() {
        // NIST SP 800-38A F.5.1, first block.
        let key = hex::decode("2b7e151628aed2a6abf7158809cf4f3c").unwrap();
        let iv = hex::decode("f0f1f2f3f4f5f6f7f8f9fafbfcfdfeff").unwrap();
        let mut block = hex::decode("6bc1bee22e409f96e93d7e117393172a").unwrap();
        Aes128Ctr::new(key.as_slice().into(), iv.as_slice().into()).apply_keystream(&mut block);
        assert_eq!(hex::encode(block), "874d6191b620e3261bef6864990db6ce");
    }

    #[test]
    fn round_trip_proves_identity() {
        let coprocessor = testing::coprocessor();
        let mut rng = rand_core::OsRng;
        let client = AuthSetupClient::new(&mut rng);
        let response = respond(&client.request(), &coprocessor, &mut rng).unwrap();
        assert_eq!(
            response.len(),
            32 + 4 + testing::CERTIFICATE_PKCS7.len() + 4 + 64
        );
        let proof = client.read_response(&response).unwrap();
        assert_eq!(proof.certificate, testing::CERTIFICATE_PKCS7);
        let signature = Signature::from_slice(&proof.signature).unwrap();
        coprocessor
            .identity()
            .verifying_key()
            .verify_prehash(&proof.signed_digest, &signature)
            .expect("receiver's MFi signature verifies");
    }

    #[test]
    fn rejects_bad_requests() {
        let coprocessor = testing::coprocessor();
        let mut rng = rand_core::OsRng;
        for request in [vec![], vec![0x01; 10], {
            let mut r = vec![0x02];
            r.extend([9u8; 32]);
            r
        }] {
            assert!(matches!(
                respond(&request, &coprocessor, &mut rng),
                Err(MfiSapError::BadRequest { .. })
            ));
        }
        // All-zero public key is low-order.
        let mut zero = vec![0x01];
        zero.extend([0u8; 32]);
        assert!(matches!(
            respond(&zero, &coprocessor, &mut rng),
            Err(MfiSapError::WeakKey)
        ));
    }

    #[test]
    fn parses_reference_response_layout() {
        let client = AuthSetupClient::new(&mut rand_core::OsRng);
        let mut response = vec![0x11; 32];
        response.extend(3u32.to_be_bytes());
        response.extend([0x30, 0x01, 0x00]);
        response.extend(2u32.to_be_bytes());
        response.extend([0xAA, 0xBB]);
        let proof = client.read_response(&response).unwrap();
        assert_eq!(proof.certificate, [0x30, 0x01, 0x00]);
        assert_eq!(proof.signature.len(), 2);
        response.push(0);
        assert!(client.read_response(&response).is_err());
    }
}
