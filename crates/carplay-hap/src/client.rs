//! Controller (iPhone) side of pair-setup and pair-verify.
//!
//! The product never acts as a controller; this exists so the simulator and tests can drive
//! the accessory state machines through the same wire format an iPhone uses.

use bytes::Bytes;
use ed25519_dalek::{Signature, Signer, SigningKey, Verifier, VerifyingKey};
use rand_core::CryptoRngCore;
use x25519_dalek::{PublicKey, StaticSecret};
use zeroize::Zeroizing;

use crate::crypto::{self, hkdf_sha512, label_nonce};
use crate::srp::{SrpClient, SrpClientProof};
use crate::tlv8::{Tlv8, TlvType};
use crate::{SRP_USERNAME, flags, method};

/// Errors on the controller side.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum ClientError {
    /// The accessory answered with a TLV error.
    #[error("accessory returned pairing error {0}")]
    Accessory(u8),
    /// The response is malformed or fails verification.
    #[error("invalid accessory response: {0}")]
    Invalid(&'static str),
}

fn check_error(tlv: &Tlv8) -> Result<(), ClientError> {
    match tlv.get_u8(TlvType::Error) {
        Some(code) => Err(ClientError::Accessory(code)),
        None => Ok(()),
    }
}

fn decode(body: &[u8]) -> Result<Tlv8, ClientError> {
    let tlv = Tlv8::decode(body).map_err(|_| ClientError::Invalid("not TLV8"))?;
    check_error(&tlv)?;
    Ok(tlv)
}

/// The accessory's MFi proof from pair-setup M4 (method 1 only).
#[derive(Debug, Clone)]
pub struct MfiProof {
    /// The coprocessor certificate.
    pub certificate: Vec<u8>,
    /// The coprocessor signature.
    pub signature: Vec<u8>,
    /// The 32-byte challenge the accessory signed (before the chip's SHA-256).
    pub challenge: [u8; 32],
}

/// What a completed pair-setup yields.
#[derive(Debug)]
pub struct PairedAccessory {
    /// The accessory's pairing identifier.
    pub id: Vec<u8>,
    /// The accessory's long-term public key.
    pub public_key: [u8; 32],
}

/// Controller side of pair-setup (methods 0 and 1, optionally transient).
#[derive(Debug)]
pub struct PairSetupClient {
    setup_code: String,
    controller_id: Vec<u8>,
    signing_key: SigningKey,
    method: u8,
    transient: bool,
    srp: SrpClient,
    proof: Option<SrpClientProof>,
}

impl PairSetupClient {
    /// Creates a client.
    pub fn new(
        setup_code: impl Into<String>,
        controller_id: impl Into<Vec<u8>>,
        signing_key: SigningKey,
        method: u8,
        transient: bool,
        rng: &mut impl CryptoRngCore,
    ) -> Self {
        let mut private_a = Zeroizing::new([0u8; 32]);
        rng.fill_bytes(private_a.as_mut());
        Self {
            setup_code: setup_code.into(),
            controller_id: controller_id.into(),
            signing_key,
            method,
            transient,
            srp: SrpClient::new(private_a.as_ref()),
            proof: None,
        }
    }

    /// M1.
    pub fn m1(&self) -> Bytes {
        let mut tlv = Tlv8::new()
            .with_u8(TlvType::State, 1)
            .with_u8(TlvType::Method, self.method);
        if self.transient {
            tlv.push(TlvType::Flags, flags::encode(flags::TRANSIENT));
        }
        tlv.encode()
    }

    /// Handles M2, returns M3.
    pub fn m3(&mut self, m2: &[u8]) -> Result<Bytes, ClientError> {
        let tlv = decode(m2)?;
        if tlv.get_u8(TlvType::State) != Some(2) {
            return Err(ClientError::Invalid("expected state 2"));
        }
        let salt = tlv.get(TlvType::Salt).ok_or(ClientError::Invalid("salt"))?;
        let server_public = tlv
            .get(TlvType::PublicKey)
            .ok_or(ClientError::Invalid("public key"))?;
        let proof = self
            .srp
            .prove(SRP_USERNAME, &self.setup_code, salt, server_public);
        let body = Tlv8::new()
            .with_u8(TlvType::State, 3)
            .with(TlvType::PublicKey, self.srp.public_key())
            .with(TlvType::Proof, proof.proof)
            .encode();
        self.proof = Some(proof);
        Ok(body)
    }

    /// Handles M4. Returns the MFi proof if the accessory sent one, and the M5 body unless the
    /// pairing is transient. The SRP session key is available from [`Self::session_key`].
    pub fn m5(&self, m4: &[u8]) -> Result<(Option<MfiProof>, Option<Bytes>), ClientError> {
        let tlv = decode(m4)?;
        let proof = self
            .proof
            .as_ref()
            .ok_or(ClientError::Invalid("no M3 sent"))?;
        if tlv.get(TlvType::Proof).map(AsRef::as_ref) != Some(&proof.expected_server_proof[..]) {
            return Err(ClientError::Invalid("server proof mismatch"));
        }
        let encrypt_key = hkdf_sha512::<32>(
            &proof.session_key,
            b"Pair-Setup-Encrypt-Salt",
            b"Pair-Setup-Encrypt-Info",
        );
        let mfi = match tlv.get(TlvType::EncryptedData) {
            Some(encrypted) if self.method == method::PAIR_SETUP_WITH_AUTH => {
                let plaintext =
                    crypto::open(&encrypt_key, &label_nonce(b"PS-Msg04"), &[], encrypted)
                        .map_err(|_| ClientError::Invalid("cannot decrypt M4"))?;
                let sub = Tlv8::decode(&plaintext).map_err(|_| ClientError::Invalid("M4 TLV"))?;
                let challenge = hkdf_sha512::<32>(
                    &proof.session_key,
                    b"MFi-Pair-Setup-Salt",
                    b"MFi-Pair-Setup-Info",
                );
                Some(MfiProof {
                    certificate: sub
                        .get(TlvType::Certificate)
                        .ok_or(ClientError::Invalid("certificate"))?
                        .to_vec(),
                    signature: sub
                        .get(TlvType::Signature)
                        .ok_or(ClientError::Invalid("signature"))?
                        .to_vec(),
                    challenge: *challenge,
                })
            }
            _ => None,
        };
        if self.transient {
            return Ok((mfi, None));
        }

        let controller_x = hkdf_sha512::<32>(
            &proof.session_key,
            b"Pair-Setup-Controller-Sign-Salt",
            b"Pair-Setup-Controller-Sign-Info",
        );
        let ltpk = self.signing_key.verifying_key().to_bytes();
        let mut info = controller_x.to_vec();
        info.extend_from_slice(&self.controller_id);
        info.extend_from_slice(&ltpk);
        let signature = self.signing_key.sign(&info);
        let sub = Tlv8::new()
            .with(TlvType::Identifier, self.controller_id.clone())
            .with(TlvType::PublicKey, ltpk)
            .with(TlvType::Signature, signature.to_bytes());
        let encrypted = crypto::seal(&encrypt_key, &label_nonce(b"PS-Msg05"), &[], &sub.encode());
        Ok((
            mfi,
            Some(
                Tlv8::new()
                    .with_u8(TlvType::State, 5)
                    .with(TlvType::EncryptedData, encrypted)
                    .encode(),
            ),
        ))
    }

    /// Handles M6 and returns the accessory's long-term identity.
    pub fn finish(&self, m6: &[u8]) -> Result<PairedAccessory, ClientError> {
        let tlv = decode(m6)?;
        let proof = self
            .proof
            .as_ref()
            .ok_or(ClientError::Invalid("no M3 sent"))?;
        let encrypt_key = hkdf_sha512::<32>(
            &proof.session_key,
            b"Pair-Setup-Encrypt-Salt",
            b"Pair-Setup-Encrypt-Info",
        );
        let encrypted = tlv
            .get(TlvType::EncryptedData)
            .ok_or(ClientError::Invalid("encrypted data"))?;
        let plaintext = crypto::open(&encrypt_key, &label_nonce(b"PS-Msg06"), &[], encrypted)
            .map_err(|_| ClientError::Invalid("cannot decrypt M6"))?;
        let sub = Tlv8::decode(&plaintext).map_err(|_| ClientError::Invalid("M6 TLV"))?;
        let id = sub
            .get(TlvType::Identifier)
            .ok_or(ClientError::Invalid("identifier"))?;
        let public_key: [u8; 32] = sub
            .get(TlvType::PublicKey)
            .and_then(|k| k.as_ref().try_into().ok())
            .ok_or(ClientError::Invalid("public key"))?;
        let signature = sub
            .get(TlvType::Signature)
            .and_then(|s| Signature::from_slice(s).ok())
            .ok_or(ClientError::Invalid("signature"))?;
        let accessory_x = hkdf_sha512::<32>(
            &proof.session_key,
            b"Pair-Setup-Accessory-Sign-Salt",
            b"Pair-Setup-Accessory-Sign-Info",
        );
        let mut info = accessory_x.to_vec();
        info.extend_from_slice(id);
        info.extend_from_slice(&public_key);
        VerifyingKey::from_bytes(&public_key)
            .map_err(|_| ClientError::Invalid("accessory key"))?
            .verify(&info, &signature)
            .map_err(|_| ClientError::Invalid("accessory signature"))?;
        Ok(PairedAccessory {
            id: id.to_vec(),
            public_key,
        })
    }

    /// The SRP session key after M4 (used directly for transient pairings).
    pub fn session_key(&self) -> Option<&[u8]> {
        self.proof.as_ref().map(|p| p.session_key.as_slice())
    }
}

/// Controller side of pair-verify.
pub struct PairVerifyClient {
    controller_id: Vec<u8>,
    signing_key: SigningKey,
    accessory_public_key: [u8; 32],
    secret: StaticSecret,
    public: [u8; 32],
    shared: Option<Zeroizing<[u8; 32]>>,
}

impl std::fmt::Debug for PairVerifyClient {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PairVerifyClient")
            .field(
                "controller_id",
                &String::from_utf8_lossy(&self.controller_id),
            )
            .finish_non_exhaustive()
    }
}

impl PairVerifyClient {
    /// Creates a client that expects the accessory to hold `accessory_public_key`.
    pub fn new(
        controller_id: impl Into<Vec<u8>>,
        signing_key: SigningKey,
        accessory_public_key: [u8; 32],
        rng: &mut impl CryptoRngCore,
    ) -> Self {
        let secret = StaticSecret::random_from_rng(rng);
        let public = PublicKey::from(&secret).to_bytes();
        Self {
            controller_id: controller_id.into(),
            signing_key,
            accessory_public_key,
            secret,
            public,
            shared: None,
        }
    }

    /// M1.
    pub fn m1(&self) -> Bytes {
        Tlv8::new()
            .with_u8(TlvType::State, 1)
            .with(TlvType::PublicKey, self.public)
            .encode()
    }

    /// Handles M2 (verifying the accessory) and returns M3.
    pub fn m3(&mut self, m2: &[u8]) -> Result<Bytes, ClientError> {
        let tlv = decode(m2)?;
        let accessory_public: [u8; 32] = tlv
            .get(TlvType::PublicKey)
            .and_then(|k| k.as_ref().try_into().ok())
            .ok_or(ClientError::Invalid("public key"))?;
        let shared = Zeroizing::new(
            self.secret
                .diffie_hellman(&PublicKey::from(accessory_public))
                .to_bytes(),
        );
        let session_key = hkdf_sha512::<32>(
            shared.as_ref(),
            b"Pair-Verify-Encrypt-Salt",
            b"Pair-Verify-Encrypt-Info",
        );
        let encrypted = tlv
            .get(TlvType::EncryptedData)
            .ok_or(ClientError::Invalid("encrypted data"))?;
        let plaintext = crypto::open(&session_key, &label_nonce(b"PV-Msg02"), &[], encrypted)
            .map_err(|_| ClientError::Invalid("cannot decrypt M2"))?;
        let sub = Tlv8::decode(&plaintext).map_err(|_| ClientError::Invalid("M2 TLV"))?;
        let accessory_id = sub
            .get(TlvType::Identifier)
            .ok_or(ClientError::Invalid("identifier"))?;
        let signature = sub
            .get(TlvType::Signature)
            .and_then(|s| Signature::from_slice(s).ok())
            .ok_or(ClientError::Invalid("signature"))?;
        let mut info = accessory_public.to_vec();
        info.extend_from_slice(accessory_id);
        info.extend_from_slice(&self.public);
        VerifyingKey::from_bytes(&self.accessory_public_key)
            .map_err(|_| ClientError::Invalid("accessory key"))?
            .verify(&info, &signature)
            .map_err(|_| ClientError::Invalid("accessory signature"))?;

        let mut info = self.public.to_vec();
        info.extend_from_slice(&self.controller_id);
        info.extend_from_slice(&accessory_public);
        let signature = self.signing_key.sign(&info);
        let sub = Tlv8::new()
            .with(TlvType::Identifier, self.controller_id.clone())
            .with(TlvType::Signature, signature.to_bytes());
        let encrypted = crypto::seal(&session_key, &label_nonce(b"PV-Msg03"), &[], &sub.encode());
        self.shared = Some(shared);
        Ok(Tlv8::new()
            .with_u8(TlvType::State, 3)
            .with(TlvType::EncryptedData, encrypted)
            .encode())
    }

    /// Handles M4 and returns the shared secret.
    pub fn finish(&mut self, m4: &[u8]) -> Result<Zeroizing<[u8; 32]>, ClientError> {
        let tlv = decode(m4)?;
        if tlv.get_u8(TlvType::State) != Some(4) {
            return Err(ClientError::Invalid("expected state 4"));
        }
        self.shared.take().ok_or(ClientError::Invalid("no M3 sent"))
    }
}
