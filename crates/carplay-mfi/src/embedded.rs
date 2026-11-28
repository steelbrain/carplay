//! The identity compiled into the binary (feature `embedded-identity`), so a receiver runs
//! without installing key files.
//!
//! The build takes `$CARPLAY_EMBED_IDENTITY_DIR`, else the git-ignored
//! `identities/offline-mfi/`, else the checked-in development identity (see `build.rs`).
//! A binary built with a real identity contains its private key: anyone who has the binary
//! can extract it, so share such builds only as the identity's licence allows.

use crate::{Error, Identity};

/// Where the embedded identity came from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EmbeddedSource {
    /// An identity supplied at build time (normally an Apple-issued one).
    Supplied,
    /// The checked-in development identity: self-signed, rejected by iPhones.
    Development,
}

impl EmbeddedSource {
    /// A short description for logs.
    pub fn describe(self) -> &'static str {
        match self {
            Self::Supplied => "identity embedded at build time",
            Self::Development => {
                "development identity embedded at build time (self-signed; iPhones reject it)"
            }
        }
    }
}

/// Where the embedded identity came from.
pub const SOURCE: EmbeddedSource = include!(concat!(env!("OUT_DIR"), "/embedded-source.rs"));

const CERTIFICATE_PKCS7: &[u8] =
    include_bytes!(concat!(env!("OUT_DIR"), "/embedded-certificate.p7b"));
const PRIVATE_KEY_PKCS8: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/embedded-identity.pk8"));

/// The embedded identity.
pub fn identity() -> Result<Identity, Error> {
    Identity::from_der(CERTIFICATE_PKCS7, PRIVATE_KEY_PKCS8)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn embedded_identity_loads() {
        let identity = identity().unwrap();
        if SOURCE == EmbeddedSource::Development {
            assert_eq!(
                identity.common_name(),
                "IPA_DEVELOPMENT_ONLY_NOT_APPLE_ISSUED"
            );
        }
    }
}
