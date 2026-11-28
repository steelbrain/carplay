use std::path::PathBuf;

/// Errors from loading an identity or producing a signature.
#[derive(Debug, thiserror::Error)]
pub enum Error {
    /// An identity file could not be read.
    #[error("cannot read {path}: {source}")]
    Read {
        /// The file that failed.
        path: PathBuf,
        /// The underlying I/O error.
        #[source]
        source: std::io::Error,
    },
    /// The certificate blob is not a PKCS#7 `SignedData` carrying exactly one X.509 certificate.
    #[error("invalid accessory certificate: {0}")]
    Certificate(String),
    /// The private key is not a PKCS#8-encoded P-256 key.
    #[error("invalid accessory private key: {0}")]
    PrivateKey(String),
    /// The private key does not belong to the certificate's public key.
    #[error("the private key does not match the certificate's public key")]
    KeyMismatch,
    /// The challenge has a length the coprocessor does not accept.
    #[error("challenge must be {expected} bytes, got {actual}")]
    ChallengeLength {
        /// Accepted length in bytes.
        expected: usize,
        /// Length that was supplied.
        actual: usize,
    },
    /// The signing operation failed.
    #[error("signing failed: {0}")]
    Signing(String),
}
