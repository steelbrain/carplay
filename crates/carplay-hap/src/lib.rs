//! HomeKit-style pairing as used by AirPlay and CarPlay receivers, and the encrypted framing
//! that protects the session afterwards.
//!
//! - [`tlv8`]: the TLV8 encoding of pairing messages;
//! - [`srp`]: SRP-6a (3072-bit, SHA-512) as HomeKit pair-setup uses it;
//! - [`PairSetupServer`] / [`PairVerifyServer`]: accessory-side state machines;
//! - [`client`]: the controller (iPhone) side, used by the simulator and tests;
//! - [`keys`]: channel key derivation (control, events, data streams);
//! - [`channel`]: ChaCha20-Poly1305 framing for byte streams.
//!
//! CarPlay runs ordinary pair-setup (method 0, setup code `3939`), then pair-verify; the MFi
//! proof travels separately over `/auth-setup` (see [`mfi_sap`]). An iPhone runs the full
//! pair-setup again on every connection, under the same controller identifier.

pub mod channel;
pub mod client;
pub mod crypto;
pub mod keys;
pub mod mfi_sap;
mod pair_setup;
mod pair_verify;
pub mod srp;
mod store;
pub mod tlv8;

use bytes::Bytes;
pub use pair_setup::{MAX_CONTROLLERS, PairSetupServer, SRP_USERNAME, SetupOutcome, flags, method};
pub use pair_verify::{PairVerifyServer, VerifiedSession};
pub use store::{
    AccessoryIdentity, ControllerPairing, MemoryPairingStore, PairingStore, StoreError,
    key_fingerprint,
};

/// The setup code AirPlay and CarPlay use for pair-setup.
pub const AIRPLAY_SETUP_CODE: &str = "3939";

/// The response to one pairing request.
#[derive(Debug)]
pub enum PairingResponse<T> {
    /// Send `body`; the exchange continues.
    Continue(Bytes),
    /// Send `body`; the exchange finished successfully with `outcome`.
    Complete {
        /// Response body.
        body: Bytes,
        /// What the exchange established.
        outcome: T,
    },
    /// Send `body` (a TLV error); the exchange is over and failed, for `reason`. Logged only
    /// at debug here: anyone may send attempts without end, so the caller logs the outcome
    /// under a limit of its own.
    Failed {
        /// Response body.
        body: Bytes,
        /// Why, for the log.
        reason: String,
    },
}

impl<T> PairingResponse<T> {
    /// The response body to send, whatever the outcome.
    pub fn body(&self) -> &Bytes {
        match self {
            Self::Continue(body) | Self::Complete { body, .. } | Self::Failed { body, .. } => body,
        }
    }
}

/// A request that cannot be answered with a TLV error response.
#[derive(Debug, thiserror::Error)]
pub enum PairingError {
    /// The request body is not valid TLV8.
    #[error(transparent)]
    Tlv(#[from] tlv8::TlvDecodeError),
    /// A required item is missing or malformed.
    #[error("pairing request lacks a valid {0}")]
    MissingItem(&'static str),
    /// The request's state does not fit the exchange.
    #[error("unexpected pairing state {0}")]
    UnexpectedState(u8),
    /// The peer's X25519 key produced a non-contributory shared secret.
    #[error("peer sent a low-order public key")]
    WeakKey,
    /// The MFi coprocessor failed.
    #[error("MFi coprocessor: {0}")]
    Mfi(String),
}
