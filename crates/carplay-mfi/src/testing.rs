//! The checked-in development identity (`identities/dev-identity/` at the workspace root), for tests
//! and the simulator.
//!
//! It is self-signed, **not** Apple-issued, and every iPhone rejects it during MFi
//! authentication. It lets tests exercise the full signing path without the real key
//! material, which never enters the repository. A build without a real identity embeds
//! the same files (`build.rs`).

use crate::{Identity, SoftwareCoprocessor};

/// PKCS#7 `SignedData` wrapping the self-signed development certificate
/// (CN `IPA_DEVELOPMENT_ONLY_NOT_APPLE_ISSUED`).
pub const CERTIFICATE_PKCS7: &[u8] =
    include_bytes!("../../../identities/dev-identity/certificate.p7b");
/// PKCS#8 DER private key matching [`CERTIFICATE_PKCS7`].
pub const PRIVATE_KEY_PKCS8: &[u8] =
    include_bytes!("../../../identities/dev-identity/identity.pk8");

/// The development identity.
pub fn identity() -> Identity {
    Identity::from_der(CERTIFICATE_PKCS7, PRIVATE_KEY_PKCS8)
        .expect("the checked-in development identity is valid")
}

/// A software coprocessor backed by the development identity.
pub fn coprocessor() -> SoftwareCoprocessor {
    SoftwareCoprocessor::new(identity())
}
