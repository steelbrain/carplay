//! Pair-verify, accessory side: proves both ends hold their long-term keys and derives a
//! fresh X25519 shared secret for the session.
//!
//! ```text
//! M1 controller -> { State=1, PublicKey=ctrl_x25519 }
//! M2 accessory  -> { State=2, PublicKey=acc_x25519,
//!                    EncryptedData=Seal("PV-Msg02", { Identifier=acc_id,
//!                        Signature=Ed25519(acc_ltsk, acc_x25519 | acc_id | ctrl_x25519) }) }
//! M3 controller -> { State=3, EncryptedData=Seal("PV-Msg03", { Identifier=ctrl_id,
//!                        Signature=Ed25519(ctrl_ltsk, ctrl_x25519 | ctrl_id | acc_x25519) }) }
//! M4 accessory  -> { State=4 }  or  { State=4, Error=Authentication }
//! ```
//! The sealing key is `HKDF-SHA512(shared, "Pair-Verify-Encrypt-Salt", "Pair-Verify-Encrypt-Info")`.

use std::sync::Arc;

use bytes::Bytes;
use ed25519_dalek::{Signature, Signer, Verifier, VerifyingKey};
use rand_core::CryptoRngCore;
use tracing::debug;
use x25519_dalek::{EphemeralSecret, PublicKey};
use zeroize::Zeroizing;

use crate::crypto::{self, hkdf_sha512, label_nonce};
use crate::store::{AccessoryIdentity, PairingStore};
use crate::tlv8::{Tlv8, TlvError, TlvType};
use crate::{PairingError, PairingResponse};

const ENCRYPT_SALT: &[u8] = b"Pair-Verify-Encrypt-Salt";
const ENCRYPT_INFO: &[u8] = b"Pair-Verify-Encrypt-Info";

/// A verified session: who the controller is and the shared secret to derive keys from.
#[derive(Debug)]
pub struct VerifiedSession {
    /// Pairing identifier of the controller.
    pub controller_id: Vec<u8>,
    /// X25519 shared secret.
    pub shared_secret: Zeroizing<[u8; 32]>,
}

enum State {
    AwaitM1,
    AwaitM3 {
        controller_public: [u8; 32],
        accessory_public: [u8; 32],
        shared_secret: Zeroizing<[u8; 32]>,
        session_key: Zeroizing<[u8; 32]>,
    },
    Done,
}

/// Accessory side of one pair-verify exchange.
pub struct PairVerifyServer {
    identity: Arc<AccessoryIdentity>,
    store: Arc<dyn PairingStore>,
    state: State,
}

impl std::fmt::Debug for PairVerifyServer {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let state = match self.state {
            State::AwaitM1 => "AwaitM1",
            State::AwaitM3 { .. } => "AwaitM3",
            State::Done => "Done",
        };
        f.debug_struct("PairVerifyServer")
            .field("state", &state)
            .finish_non_exhaustive()
    }
}

impl PairVerifyServer {
    /// Starts an exchange.
    pub fn new(identity: Arc<AccessoryIdentity>, store: Arc<dyn PairingStore>) -> Self {
        Self {
            identity,
            store,
            state: State::AwaitM1,
        }
    }

    /// Handles one request body and returns the response body. When the exchange completes
    /// successfully the response carries the [`VerifiedSession`].
    pub fn handle(
        &mut self,
        request: &[u8],
        rng: &mut impl CryptoRngCore,
    ) -> Result<PairingResponse<VerifiedSession>, PairingError> {
        let tlv = Tlv8::decode(request)?;
        let state = tlv
            .get_u8(TlvType::State)
            .ok_or(PairingError::MissingItem("state"))?;
        match (state, &self.state) {
            (1, State::AwaitM1 | State::Done) => self.m1(&tlv, rng),
            (3, State::AwaitM3 { .. }) => Ok(self.m3(&tlv)),
            _ => Err(PairingError::UnexpectedState(state)),
        }
    }

    fn m1(
        &mut self,
        tlv: &Tlv8,
        rng: &mut impl CryptoRngCore,
    ) -> Result<PairingResponse<VerifiedSession>, PairingError> {
        let controller_public: [u8; 32] = tlv
            .get(TlvType::PublicKey)
            .and_then(|v| v.as_ref().try_into().ok())
            .ok_or(PairingError::MissingItem("public key"))?;

        let secret = EphemeralSecret::random_from_rng(&mut *rng);
        let accessory_public = PublicKey::from(&secret).to_bytes();
        let shared = secret.diffie_hellman(&PublicKey::from(controller_public));
        if !shared.was_contributory() {
            return Err(PairingError::WeakKey);
        }
        let shared_secret = Zeroizing::new(shared.to_bytes());
        let session_key = hkdf_sha512::<32>(shared_secret.as_ref(), ENCRYPT_SALT, ENCRYPT_INFO);

        let accessory_id = self.identity.pairing_id().as_bytes();
        let mut info = Vec::with_capacity(64 + accessory_id.len());
        info.extend_from_slice(&accessory_public);
        info.extend_from_slice(accessory_id);
        info.extend_from_slice(&controller_public);
        let signature = self.identity.signing_key().sign(&info);

        let sub = Tlv8::new()
            .with(TlvType::Identifier, accessory_id)
            .with(TlvType::Signature, signature.to_bytes());
        let encrypted = crypto::seal(&session_key, &label_nonce(b"PV-Msg02"), &[], &sub.encode());

        self.state = State::AwaitM3 {
            controller_public,
            accessory_public,
            shared_secret,
            session_key,
        };
        Ok(PairingResponse::Continue(
            Tlv8::new()
                .with_u8(TlvType::State, 2)
                .with(TlvType::PublicKey, accessory_public)
                .with(TlvType::EncryptedData, encrypted)
                .encode(),
        ))
    }

    fn m3(&mut self, tlv: &Tlv8) -> PairingResponse<VerifiedSession> {
        let State::AwaitM3 {
            controller_public,
            accessory_public,
            shared_secret,
            session_key,
        } = std::mem::replace(&mut self.state, State::Done)
        else {
            unreachable!("m3 is only dispatched in AwaitM3");
        };
        match verify_m3(
            tlv,
            &session_key,
            &controller_public,
            &accessory_public,
            self.store.as_ref(),
        ) {
            Ok(controller_id) => {
                debug!(
                    controller = %String::from_utf8_lossy(&controller_id),
                    "pair-verify succeeded"
                );
                PairingResponse::Complete {
                    body: Tlv8::new().with_u8(TlvType::State, 4).encode(),
                    outcome: VerifiedSession {
                        controller_id,
                        shared_secret,
                    },
                }
            }
            Err(reason) => {
                debug!(reason, "pair-verify failed");
                PairingResponse::Failed {
                    body: error_body(4, TlvError::Authentication),
                    reason: format!("M3 rejected: {reason}"),
                }
            }
        }
    }
}

fn verify_m3(
    tlv: &Tlv8,
    session_key: &[u8; 32],
    controller_public: &[u8; 32],
    accessory_public: &[u8; 32],
    store: &dyn PairingStore,
) -> Result<Vec<u8>, &'static str> {
    let encrypted = tlv
        .get(TlvType::EncryptedData)
        .ok_or("missing encrypted data")?;
    let plaintext = crypto::open(session_key, &label_nonce(b"PV-Msg03"), &[], encrypted)
        .map_err(|_| "cannot decrypt M3")?;
    let sub = Tlv8::decode(&plaintext).map_err(|_| "malformed M3 sub-TLV")?;
    let controller_id = sub.get(TlvType::Identifier).ok_or("missing identifier")?;
    let signature = sub
        .get(TlvType::Signature)
        .and_then(|s| Signature::from_slice(s).ok())
        .ok_or("missing or malformed signature")?;
    let pairing = store.get(controller_id).ok_or("unknown controller")?;
    let key = VerifyingKey::from_bytes(&pairing.public_key).map_err(|_| "stored key invalid")?;
    let mut info = Vec::with_capacity(64 + controller_id.len());
    info.extend_from_slice(controller_public);
    info.extend_from_slice(controller_id);
    info.extend_from_slice(accessory_public);
    key.verify(&info, &signature)
        .map_err(|_| "controller signature invalid")?;
    Ok(controller_id.to_vec())
}

pub(crate) fn error_body(state: u8, error: TlvError) -> Bytes {
    Tlv8::new()
        .with_u8(TlvType::State, state)
        .with_u8(TlvType::Error, error as u8)
        .encode()
}
