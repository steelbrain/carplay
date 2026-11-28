//! Pair-setup, accessory side.
//!
//! ```text
//! M1 controller -> { State=1, Method, [Flags] }
//! M2 accessory  -> { State=2, Salt, PublicKey=B, [Flags] }
//! M3 controller -> { State=3, PublicKey=A, Proof=M1 }
//! M4 accessory  -> { State=4, Proof=M2, [EncryptedData=Seal("PS-Msg04", { Signature, Certificate })] }
//!                  (the encrypted MFi proof is present when Method = PairSetupWithAuth)
//!   -- transient pairings stop here; the SRP session key protects the session --
//! M5 controller -> { State=5, EncryptedData=Seal("PS-Msg05", { Identifier, PublicKey=LTPK, Signature }) }
//! M6 accessory  -> { State=6, EncryptedData=Seal("PS-Msg06", { Identifier, PublicKey=LTPK, Signature }) }
//! ```
//!
//! The sealing key is `HKDF-SHA512(K, "Pair-Setup-Encrypt-Salt", "Pair-Setup-Encrypt-Info")`.
//! The MFi proof is the coprocessor's signature over
//! `SHA-256(HKDF-SHA512(K, "MFi-Pair-Setup-Salt", "MFi-Pair-Setup-Info"))`.
//!
//! M5 stores the controller. One that is stored already may always pair again (an iPhone
//! runs pair-setup on every connection); one that is not is stored only while
//! [`PairSetupServer::with_new_controllers`] allows it, and only while fewer than
//! [`MAX_CONTROLLERS`] are stored.

use std::sync::{Arc, Mutex, PoisonError};

use carplay_mfi::Coprocessor;
use ed25519_dalek::{Signature, Signer, Verifier, VerifyingKey};
use rand_core::CryptoRngCore;
use sha2::{Digest, Sha256};
use tracing::debug;
use zeroize::Zeroizing;

use crate::crypto::{self, hkdf_sha512, label_nonce};
use crate::pair_verify::error_body;
use crate::srp::SrpServer;
use crate::store::{AccessoryIdentity, ControllerPairing, PairingStore};
use crate::tlv8::{Tlv8, TlvError, TlvType};
use crate::{PairingError, PairingResponse};

/// SRP username for pair-setup.
pub const SRP_USERNAME: &str = "Pair-Setup";

/// Pair-setup methods.
pub mod method {
    /// Plain pair-setup with a setup code.
    pub const PAIR_SETUP: u8 = 0;
    /// Pair-setup with MFi authentication of the accessory.
    pub const PAIR_SETUP_WITH_AUTH: u8 = 1;
}

/// Pairing flags.
pub mod flags {
    /// Transient pairing: stop after M4, nothing is stored.
    pub const TRANSIENT: u64 = 0x10;
    /// Split pairing: transient now, with the option to upgrade later.
    pub const SPLIT: u64 = 0x0100_0000;

    /// Encodes flags as HAP does: little-endian, minimal length (at least one byte).
    pub fn encode(flags: u64) -> Vec<u8> {
        let bytes = flags.to_le_bytes();
        let len = bytes.iter().rposition(|&b| b != 0).map_or(1, |i| i + 1);
        bytes[..len].to_vec()
    }
}

const ENCRYPT_SALT: &[u8] = b"Pair-Setup-Encrypt-Salt";
const ENCRYPT_INFO: &[u8] = b"Pair-Setup-Encrypt-Info";
const MFI_SALT: &[u8] = b"MFi-Pair-Setup-Salt";
const MFI_INFO: &[u8] = b"MFi-Pair-Setup-Info";
const CONTROLLER_SIGN_SALT: &[u8] = b"Pair-Setup-Controller-Sign-Salt";
const CONTROLLER_SIGN_INFO: &[u8] = b"Pair-Setup-Controller-Sign-Info";
const ACCESSORY_SIGN_SALT: &[u8] = b"Pair-Setup-Accessory-Sign-Salt";
const ACCESSORY_SIGN_INFO: &[u8] = b"Pair-Setup-Accessory-Sign-Info";

/// Most controllers pair-setup stores. Past them a controller that is not stored yet is
/// refused (`MaxPeers`, in M6), and one that is may still pair again. It bounds the store,
/// which every new controller adds to; a head unit has a few phones.
pub const MAX_CONTROLLERS: usize = 16;

/// Held from the look into the store until the controller is stored, so two exchanges at M5
/// at once cannot both take the last place, whichever store they share.
static STORING: Mutex<()> = Mutex::new(());

/// How a pair-setup exchange ended.
#[derive(Debug)]
pub enum SetupOutcome {
    /// Transient pairing (M1–M4): nothing stored; the session is keyed from the SRP key.
    Transient {
        /// SRP shared session key `K` (64 bytes).
        session_key: Zeroizing<Vec<u8>>,
    },
    /// Full pairing (M1–M6): the controller's long-term key was stored.
    Paired {
        /// Pairing identifier of the controller.
        controller_id: Vec<u8>,
        /// The long-term public key it presented, now the stored one.
        public_key: [u8; 32],
        /// The key stored for it before, if it had paired already.
        previous_key: Option<[u8; 32]>,
    },
}

enum State {
    AwaitM1,
    AwaitM3 {
        srp: Box<SrpServer>,
        method: u8,
        transient: bool,
    },
    AwaitM5 {
        session_key: Zeroizing<Vec<u8>>,
    },
    Done,
}

/// Whether a controller that is not stored may be, asked at its M5.
type NewControllers = Box<dyn Fn() -> bool + Send + Sync>;

/// Accessory side of one pair-setup exchange.
pub struct PairSetupServer {
    setup_code: String,
    identity: Arc<AccessoryIdentity>,
    store: Arc<dyn PairingStore>,
    coprocessor: Option<Arc<dyn Coprocessor>>,
    /// `None`: always (up to [`MAX_CONTROLLERS`]).
    new_controllers: Option<NewControllers>,
    state: State,
}

impl std::fmt::Debug for PairSetupServer {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let state = match self.state {
            State::AwaitM1 => "AwaitM1",
            State::AwaitM3 { .. } => "AwaitM3",
            State::AwaitM5 { .. } => "AwaitM5",
            State::Done => "Done",
        };
        f.debug_struct("PairSetupServer")
            .field("state", &state)
            .field("mfi", &self.coprocessor.is_some())
            .field("new_controllers_asked", &self.new_controllers.is_some())
            .finish_non_exhaustive()
    }
}

impl PairSetupServer {
    /// Starts an exchange. With a coprocessor, `PairSetupWithAuth` requests get an MFi proof.
    pub fn new(
        setup_code: impl Into<String>,
        identity: Arc<AccessoryIdentity>,
        store: Arc<dyn PairingStore>,
        coprocessor: Option<Arc<dyn Coprocessor>>,
    ) -> Self {
        Self {
            setup_code: setup_code.into(),
            identity,
            store,
            coprocessor,
            new_controllers: None,
            state: State::AwaitM1,
        }
    }

    /// Stores a controller that is not stored yet only if `allowed()` says so when its M5
    /// arrives; otherwise M5 is answered `Unavailable`, as a HAP accessory that is paired
    /// already answers a new pair-setup. A controller
    /// that is stored may pair again whatever it says. Without this, any controller may pair
    /// (up to [`MAX_CONTROLLERS`]).
    #[must_use]
    pub fn with_new_controllers(
        mut self,
        allowed: impl Fn() -> bool + Send + Sync + 'static,
    ) -> Self {
        self.new_controllers = Some(Box::new(allowed));
        self
    }

    /// Handles one request body and returns the response body.
    pub fn handle(
        &mut self,
        request: &[u8],
        rng: &mut impl CryptoRngCore,
    ) -> Result<PairingResponse<SetupOutcome>, PairingError> {
        let tlv = Tlv8::decode(request)?;
        let state = tlv
            .get_u8(TlvType::State)
            .ok_or(PairingError::MissingItem("state"))?;
        match (state, &self.state) {
            (1, _) => Ok(self.m1(&tlv, rng)),
            (3, State::AwaitM3 { .. }) => self.m3(&tlv),
            (5, State::AwaitM5 { .. }) => Ok(self.m5(&tlv)),
            _ => Err(PairingError::UnexpectedState(state)),
        }
    }

    fn m1(&mut self, tlv: &Tlv8, rng: &mut impl CryptoRngCore) -> PairingResponse<SetupOutcome> {
        let method = tlv.get_u8(TlvType::Method).unwrap_or(method::PAIR_SETUP);
        let pairing_flags = tlv.get_uint(TlvType::Flags).unwrap_or(0);
        let transient = pairing_flags & flags::TRANSIENT != 0;
        if method == method::PAIR_SETUP_WITH_AUTH && self.coprocessor.is_none() {
            let reason =
                "the controller asked for MFi pair-setup, but no coprocessor is configured";
            debug!(reason, "pair-setup M1 rejected");
            return PairingResponse::Failed {
                body: error_body(2, TlvError::Unavailable),
                reason: reason.into(),
            };
        }

        let mut salt = [0u8; 16];
        rng.fill_bytes(&mut salt);
        let srp = SrpServer::generate(SRP_USERNAME, &self.setup_code, &salt, rng);

        // Item order: State, PublicKey, Salt.
        let mut response = Tlv8::new()
            .with_u8(TlvType::State, 2)
            .with(TlvType::PublicKey, srp.public_key())
            .with(TlvType::Salt, salt);
        if transient {
            response.push(TlvType::Flags, flags::encode(flags::TRANSIENT));
        }
        debug!(method, transient, "pair-setup M1");
        self.state = State::AwaitM3 {
            srp: Box::new(srp),
            method,
            transient,
        };
        PairingResponse::Continue(response.encode())
    }

    fn m3(&mut self, tlv: &Tlv8) -> Result<PairingResponse<SetupOutcome>, PairingError> {
        let State::AwaitM3 {
            srp,
            method,
            transient,
        } = std::mem::replace(&mut self.state, State::Done)
        else {
            unreachable!("m3 is only dispatched in AwaitM3");
        };
        let client_public = tlv
            .get(TlvType::PublicKey)
            .ok_or(PairingError::MissingItem("public key"))?;
        let client_proof = tlv
            .get(TlvType::Proof)
            .ok_or(PairingError::MissingItem("proof"))?;
        let session = match srp.verify_client(client_public, client_proof) {
            Ok(session) => session,
            Err(err) => {
                debug!(%err, "pair-setup M3 rejected");
                return Ok(PairingResponse::Failed {
                    body: error_body(4, TlvError::Authentication),
                    reason: format!("M3 rejected: {err}"),
                });
            }
        };

        let mut response = Tlv8::new()
            .with_u8(TlvType::State, 4)
            .with(TlvType::Proof, session.server_proof);

        if method == method::PAIR_SETUP_WITH_AUTH
            && let Some(coprocessor) = &self.coprocessor
        {
            // A gen-3 coprocessor signs a 32-byte digest as-is; it is given
            // SHA-256(challenge), making this ordinary ECDSA-P256/SHA-256 over the challenge.
            let challenge = hkdf_sha512::<32>(&session.session_key, MFI_SALT, MFI_INFO);
            let digest = Sha256::digest(challenge.as_ref());
            let signature = coprocessor
                .sign_digest(&digest)
                .map_err(|e| PairingError::Mfi(e.to_string()))?;
            let proof = Tlv8::new()
                .with(TlvType::Signature, signature)
                .with(TlvType::Certificate, coprocessor.certificate());
            let key = hkdf_sha512::<32>(&session.session_key, ENCRYPT_SALT, ENCRYPT_INFO);
            response.push(
                TlvType::EncryptedData,
                crypto::seal(&key, &label_nonce(b"PS-Msg04"), &[], &proof.encode()),
            );
        }

        if transient {
            debug!("transient pair-setup complete");
            return Ok(PairingResponse::Complete {
                body: response.encode(),
                outcome: SetupOutcome::Transient {
                    session_key: session.session_key,
                },
            });
        }
        self.state = State::AwaitM5 {
            session_key: session.session_key,
        };
        Ok(PairingResponse::Continue(response.encode()))
    }

    fn m5(&mut self, tlv: &Tlv8) -> PairingResponse<SetupOutcome> {
        let State::AwaitM5 { session_key } = std::mem::replace(&mut self.state, State::Done) else {
            unreachable!("m5 is only dispatched in AwaitM5");
        };
        let encrypt_key = hkdf_sha512::<32>(&session_key, ENCRYPT_SALT, ENCRYPT_INFO);
        let controller = match verify_m5(tlv, &session_key, &encrypt_key) {
            Ok(controller) => controller,
            Err(reason) => {
                debug!(reason, "pair-setup M5 rejected");
                return PairingResponse::Failed {
                    body: error_body(6, TlvError::Authentication),
                    reason: format!("M5 rejected: {reason}"),
                };
            }
        };
        let (controller_id, public_key) = (controller.id.clone(), controller.public_key);
        let previous_key = match self.store_controller(controller) {
            Ok(previous_key) => previous_key,
            Err((error, reason)) => {
                debug!(reason, "pair-setup M5 refused");
                return PairingResponse::Failed {
                    body: error_body(6, error),
                    reason,
                };
            }
        };

        let accessory_x = hkdf_sha512::<32>(&session_key, ACCESSORY_SIGN_SALT, ACCESSORY_SIGN_INFO);
        let accessory_id = self.identity.pairing_id().as_bytes();
        let ltpk = self.identity.public_key().to_bytes();
        let mut info = Vec::with_capacity(32 + accessory_id.len() + 32);
        info.extend_from_slice(accessory_x.as_ref());
        info.extend_from_slice(accessory_id);
        info.extend_from_slice(&ltpk);
        let signature = self.identity.signing_key().sign(&info);
        let sub = Tlv8::new()
            .with(TlvType::Identifier, accessory_id)
            .with(TlvType::PublicKey, ltpk)
            .with(TlvType::Signature, signature.to_bytes());
        let encrypted = crypto::seal(&encrypt_key, &label_nonce(b"PS-Msg06"), &[], &sub.encode());
        debug!(
            controller = %String::from_utf8_lossy(&controller_id),
            "pair-setup complete"
        );
        PairingResponse::Complete {
            body: Tlv8::new()
                .with_u8(TlvType::State, 6)
                .with(TlvType::EncryptedData, encrypted)
                .encode(),
            outcome: SetupOutcome::Paired {
                controller_id,
                public_key,
                previous_key,
            },
        }
    }

    /// Stores `controller` (M5 verified it) if it may be: returns the key stored for it
    /// before, if any, or the error M6 carries and why.
    fn store_controller(
        &self,
        controller: ControllerPairing,
    ) -> Result<Option<[u8; 32]>, (TlvError, String)> {
        let _storing = STORING.lock().unwrap_or_else(PoisonError::into_inner);
        let previous_key = self
            .store
            .get(&controller.id)
            .map(|stored| stored.public_key);
        if previous_key.is_none() {
            if !self
                .new_controllers
                .as_ref()
                .is_none_or(|allowed| allowed())
            {
                return Err((
                    TlvError::Unavailable,
                    "a controller that has not paired before, while pairing is closed".to_owned(),
                ));
            }
            if self.store.list().len() >= MAX_CONTROLLERS {
                return Err((
                    TlvError::MaxPeers,
                    format!("{MAX_CONTROLLERS} controllers have paired already"),
                ));
            }
        }
        // Paired before, it may pair again. Whether an iPhone presents the same long-term key
        // every time is not confirmed (the receiver logs whether it does), so the key it
        // presents replaces the stored one. Requiring the stored key would keep anyone who
        // knows a paired iPhone's identifier from pairing in its name; it would go here, a
        // mismatch answered `Authentication`.
        self.store.put(controller).map_err(|err| {
            (
                TlvError::Unknown,
                format!("cannot store the pairing: {err}"),
            )
        })?;
        Ok(previous_key)
    }
}

fn verify_m5(
    tlv: &Tlv8,
    session_key: &[u8],
    encrypt_key: &[u8; 32],
) -> Result<ControllerPairing, &'static str> {
    let encrypted = tlv
        .get(TlvType::EncryptedData)
        .ok_or("missing encrypted data")?;
    let plaintext = crypto::open(encrypt_key, &label_nonce(b"PS-Msg05"), &[], encrypted)
        .map_err(|_| "cannot decrypt M5")?;
    let sub = Tlv8::decode(&plaintext).map_err(|_| "malformed M5 sub-TLV")?;
    let id = sub.get(TlvType::Identifier).ok_or("missing identifier")?;
    let ltpk: [u8; 32] = sub
        .get(TlvType::PublicKey)
        .and_then(|k| k.as_ref().try_into().ok())
        .ok_or("missing or malformed public key")?;
    let signature = sub
        .get(TlvType::Signature)
        .and_then(|s| Signature::from_slice(s).ok())
        .ok_or("missing or malformed signature")?;
    let controller_x = hkdf_sha512::<32>(session_key, CONTROLLER_SIGN_SALT, CONTROLLER_SIGN_INFO);
    let mut info = Vec::with_capacity(32 + id.len() + 32);
    info.extend_from_slice(controller_x.as_ref());
    info.extend_from_slice(id);
    info.extend_from_slice(&ltpk);
    VerifyingKey::from_bytes(&ltpk)
        .map_err(|_| "invalid controller key")?
        .verify(&info, &signature)
        .map_err(|_| "controller signature invalid")?;
    Ok(ControllerPairing {
        id: id.to_vec(),
        public_key: ltpk,
        admin: true,
    })
}
