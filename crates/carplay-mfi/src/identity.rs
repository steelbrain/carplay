use std::fmt;
use std::path::Path;

use cms::content_info::ContentInfo;
use cms::signed_data::{CertificateSet, SignedData};
use der::{Decode, Encode};
use p256::ecdsa::{SigningKey, VerifyingKey};
use p256::pkcs8::DecodePrivateKey;
use x509_cert::Certificate;
use x509_cert::der::asn1::ObjectIdentifier;

use crate::Error;

/// File name of the certificate inside an identity directory.
pub const CERTIFICATE_FILE_NAME: &str = "certificate.p7b";
/// File name of the private key inside an identity directory.
pub const PRIVATE_KEY_FILE_NAME: &str = "identity.pk8";

/// `id-signedData` (RFC 5652).
const ID_SIGNED_DATA: ObjectIdentifier = ObjectIdentifier::new_unwrap("1.2.840.113549.1.7.2");
/// `commonName` attribute type.
const ID_COMMON_NAME: ObjectIdentifier = ObjectIdentifier::new_unwrap("2.5.4.3");

/// An Apple accessory identity: the PKCS#7 certificate blob plus the matching P-256 key.
///
/// Construction checks that the blob parses, carries exactly one certificate, and that the
/// certificate's public key matches the private key.
pub struct Identity {
    certificate_pkcs7: Vec<u8>,
    leaf_certificate_der: Vec<u8>,
    common_name: String,
    signing_key: SigningKey,
}

impl Identity {
    /// Loads `certificate.p7b` and `identity.pk8` from `dir`.
    pub fn load_dir(dir: &Path) -> Result<Self, Error> {
        let read = |name: &str| {
            let path = dir.join(name);
            std::fs::read(&path).map_err(|source| Error::Read { path, source })
        };
        Self::from_der(&read(CERTIFICATE_FILE_NAME)?, &read(PRIVATE_KEY_FILE_NAME)?)
    }

    /// Builds an identity from the raw PKCS#7 certificate blob and PKCS#8 private key.
    pub fn from_der(certificate_pkcs7: &[u8], private_key_pkcs8: &[u8]) -> Result<Self, Error> {
        let certificate = parse_single_certificate(certificate_pkcs7)?;
        let leaf_certificate_der = certificate
            .to_der()
            .map_err(|e| Error::Certificate(format!("re-encoding leaf certificate: {e}")))?;

        let signing_key = SigningKey::from_pkcs8_der(private_key_pkcs8)
            .map_err(|e| Error::PrivateKey(e.to_string()))?;

        if leaf_public_key(&certificate)? != *signing_key.verifying_key() {
            return Err(Error::KeyMismatch);
        }

        Ok(Self {
            certificate_pkcs7: certificate_pkcs7.to_vec(),
            leaf_certificate_der,
            common_name: common_name(&certificate).unwrap_or_default(),
            signing_key,
        })
    }

    /// The certificate exactly as a coprocessor returns it (PKCS#7 `SignedData`, DER).
    pub fn certificate_pkcs7(&self) -> &[u8] {
        &self.certificate_pkcs7
    }

    /// The leaf X.509 certificate, DER-encoded.
    pub fn leaf_certificate_der(&self) -> &[u8] {
        &self.leaf_certificate_der
    }

    /// The certificate subject's common name (for Apple identities, `IPA_<hex>`).
    pub fn common_name(&self) -> &str {
        &self.common_name
    }

    /// The public half of the identity key.
    pub fn verifying_key(&self) -> &VerifyingKey {
        self.signing_key.verifying_key()
    }

    pub(crate) fn signing_key(&self) -> &SigningKey {
        &self.signing_key
    }
}

impl fmt::Debug for Identity {
    // Never print key material.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Identity")
            .field("common_name", &self.common_name)
            .field("certificate_pkcs7_len", &self.certificate_pkcs7.len())
            .finish_non_exhaustive()
    }
}

/// The P-256 public key of the single certificate in a coprocessor certificate blob (a DER
/// PKCS#7 `SignedData`, as sent in iAP2 0xAA01).
///
/// This is what the other end of an authentication exchange verifies challenge responses
/// against. The certificate chain is not validated.
pub fn certificate_public_key(certificate_pkcs7: &[u8]) -> Result<VerifyingKey, Error> {
    leaf_public_key(&parse_single_certificate(certificate_pkcs7)?)
}

fn leaf_public_key(certificate: &Certificate) -> Result<VerifyingKey, Error> {
    let bytes = certificate
        .tbs_certificate
        .subject_public_key_info
        .subject_public_key
        .as_bytes()
        .ok_or_else(|| Error::Certificate("public key has unused bits".into()))?;
    VerifyingKey::from_sec1_bytes(bytes)
        .map_err(|_| Error::Certificate("public key is not a P-256 point".into()))
}

fn parse_single_certificate(pkcs7: &[u8]) -> Result<Certificate, Error> {
    let content_info = ContentInfo::from_der(pkcs7)
        .map_err(|e| Error::Certificate(format!("not a PKCS#7 ContentInfo: {e}")))?;
    if content_info.content_type != ID_SIGNED_DATA {
        return Err(Error::Certificate(format!(
            "content type is {}, expected signedData",
            content_info.content_type
        )));
    }
    let signed_data: SignedData = content_info
        .content
        .decode_as()
        .map_err(|e| Error::Certificate(format!("malformed SignedData: {e}")))?;
    let CertificateSet(certificates) = signed_data
        .certificates
        .ok_or_else(|| Error::Certificate("SignedData carries no certificates".into()))?;
    let mut certificates = certificates.into_vec().into_iter();
    match (certificates.next(), certificates.next()) {
        (Some(cms::cert::CertificateChoices::Certificate(certificate)), None) => Ok(certificate),
        (Some(_), None) => Err(Error::Certificate(
            "certificate is not a plain X.509 certificate".into(),
        )),
        (None, _) => Err(Error::Certificate(
            "SignedData carries no certificates".into(),
        )),
        (Some(_), Some(_)) => Err(Error::Certificate(
            "SignedData carries more than one certificate".into(),
        )),
    }
}

fn common_name(certificate: &Certificate) -> Option<String> {
    use der::{Tag, Tagged};
    certificate
        .tbs_certificate
        .subject
        .0
        .iter()
        .flat_map(|rdn| rdn.0.iter())
        .find(|attribute| attribute.oid == ID_COMMON_NAME)
        .and_then(|attribute| match attribute.value.tag() {
            // DirectoryString variants seen in practice; Apple leaf certificates use
            // TeletexString (T61String) with ASCII content.
            Tag::Utf8String | Tag::PrintableString | Tag::TeletexString | Tag::Ia5String => {
                Some(String::from_utf8_lossy(attribute.value.value()).into_owned())
            }
            _ => None,
        })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testing;

    #[test]
    fn loads_test_identity() {
        let identity = testing::identity();
        assert_eq!(
            identity.common_name(),
            "IPA_DEVELOPMENT_ONLY_NOT_APPLE_ISSUED"
        );
        assert_eq!(identity.certificate_pkcs7(), testing::CERTIFICATE_PKCS7);
        // The leaf certificate is embedded verbatim inside the PKCS#7 blob.
        let leaf = identity.leaf_certificate_der();
        assert!(
            testing::CERTIFICATE_PKCS7
                .windows(leaf.len())
                .any(|window| window == leaf)
        );
    }

    #[test]
    fn rejects_mismatched_key() {
        let other_key = SigningKey::from_bytes(&[7u8; 32].into()).expect("valid scalar");
        let other_pkcs8 = p256::pkcs8::EncodePrivateKey::to_pkcs8_der(&other_key)
            .expect("encodes")
            .as_bytes()
            .to_vec();
        let err = Identity::from_der(testing::CERTIFICATE_PKCS7, &other_pkcs8).unwrap_err();
        assert!(matches!(err, Error::KeyMismatch), "{err}");
    }

    #[test]
    fn rejects_garbage_certificate() {
        let err = Identity::from_der(&[0x30, 0x03, 0x02, 0x01, 0x00], testing::PRIVATE_KEY_PKCS8)
            .unwrap_err();
        assert!(matches!(err, Error::Certificate(_)), "{err}");
    }

    #[test]
    fn extracts_certificate_public_key() {
        let key = certificate_public_key(testing::CERTIFICATE_PKCS7).expect("parses");
        assert_eq!(&key, testing::identity().verifying_key());
        assert!(matches!(
            certificate_public_key(&[0x30, 0x03, 0x02, 0x01, 0x00]),
            Err(Error::Certificate(_))
        ));
    }

    #[test]
    fn rejects_garbage_key() {
        let err = Identity::from_der(testing::CERTIFICATE_PKCS7, &[1, 2, 3]).unwrap_err();
        assert!(matches!(err, Error::PrivateKey(_)), "{err}");
    }

    #[test]
    fn debug_does_not_leak_key() {
        let rendered = format!("{:?}", testing::identity());
        assert!(rendered.contains("IPA_DEVELOPMENT_ONLY"));
        assert!(!rendered.to_lowercase().contains("key:"));
    }
}

/// Checks a real identity when `CARPLAY_TEST_IDENTITY_DIR` points at one. Skipped otherwise,
/// because real key material never lives in the repository.
#[cfg(test)]
mod real_identity {
    use p256::ecdsa::Signature;
    use p256::ecdsa::signature::hazmat::PrehashVerifier;

    use super::*;
    use crate::{Coprocessor, SoftwareCoprocessor};

    #[test]
    fn real_identity_signs_verifiably() {
        let Some(dir) = std::env::var_os("CARPLAY_TEST_IDENTITY_DIR") else {
            return;
        };
        let identity = Identity::load_dir(Path::new(&dir)).expect("identity loads");
        assert!(identity.common_name().starts_with("IPA_"));
        let coprocessor = SoftwareCoprocessor::new(identity);
        let digest = [0x5Au8; 32];
        let raw = coprocessor.sign_digest(&digest).expect("signs");
        let signature = Signature::from_slice(&raw).expect("r||s");
        coprocessor
            .identity()
            .verifying_key()
            .verify_prehash(&digest, &signature)
            .expect("verifies");
    }
}
