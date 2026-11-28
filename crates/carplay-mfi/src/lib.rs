//! Software MFi authentication coprocessor.
//!
//! Apple accessories normally carry an MFi authentication coprocessor: a chip that stores an
//! Apple-issued X.509 certificate and the matching private key, and signs challenges from the
//! iPhone with it. This crate does the same job in software, using an accessory identity the
//! owner is licensed to use:
//!
//! - `certificate.p7b`: the certificate exactly as a generation-3 coprocessor returns it, a
//!   degenerate PKCS#7 `SignedData` that carries only the leaf certificate;
//! - `identity.pk8`: the matching ECDSA P-256 private key as PKCS#8 DER.
//!
//! [`Identity`] loads and cross-checks the pair. [`SoftwareCoprocessor`] implements the
//! [`Coprocessor`] trait, which the iAP2 and pairing layers use and which a driver for a
//! physical chip could implement too.
//!
//! Key material never leaves the process: nothing in this crate serializes the private key.

mod coprocessor;
#[cfg(feature = "embedded-identity")]
pub mod embedded;
mod error;
mod identity;
#[cfg(any(test, feature = "testing"))]
pub mod testing;

pub use coprocessor::{Coprocessor, SoftwareCoprocessor};
pub use error::Error;
pub use identity::{
    CERTIFICATE_FILE_NAME, Identity, PRIVATE_KEY_FILE_NAME, certificate_public_key,
};
