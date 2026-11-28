//! Accessory authentication: 0xAA01 certificate, 0xAA02 challenge, 0xAA03 response.
//!
//! Each carries one blob in parameter 0. 0xAA00, 0xAA04 and 0xAA05 have no parameters.

use bytes::Bytes;

use super::ids::{authentication, msg};
use super::{Message, MessageError, Param};

fn blob_message(id: u16, data: &Bytes) -> Message {
    Message::new(id, vec![Param::blob(authentication::DATA, data.clone())])
}

fn parse_blob(message: &Message, id: u16) -> Result<Bytes, MessageError> {
    message.expect_id(id)?;
    Ok(message.require(authentication::DATA)?.data.clone())
}

/// AuthenticationCertificate (0xAA01): the certificate exactly as the coprocessor returns
/// it (for generation 3, a DER PKCS#7 `SignedData` blob).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AuthenticationCertificate {
    /// The certificate blob, byte for byte.
    pub certificate: Bytes,
}

impl AuthenticationCertificate {
    /// Builds the 0xAA01 message.
    pub fn to_message(&self) -> Message {
        blob_message(msg::AUTHENTICATION_CERTIFICATE, &self.certificate)
    }

    /// Parses a 0xAA01 message.
    pub fn from_message(message: &Message) -> Result<Self, MessageError> {
        parse_blob(message, msg::AUTHENTICATION_CERTIFICATE).map(|certificate| Self { certificate })
    }
}

/// RequestAuthenticationChallengeResponse (0xAA02): the challenge to sign (32 bytes for a
/// generation-3 coprocessor).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AuthenticationChallenge {
    /// The challenge.
    pub challenge: Bytes,
}

impl AuthenticationChallenge {
    /// Builds the 0xAA02 message.
    pub fn to_message(&self) -> Message {
        blob_message(
            msg::REQUEST_AUTHENTICATION_CHALLENGE_RESPONSE,
            &self.challenge,
        )
    }

    /// Parses a 0xAA02 message.
    pub fn from_message(message: &Message) -> Result<Self, MessageError> {
        parse_blob(message, msg::REQUEST_AUTHENTICATION_CHALLENGE_RESPONSE)
            .map(|challenge| Self { challenge })
    }
}

/// AuthenticationResponse (0xAA03): the coprocessor's signature over the challenge (for
/// generation 3, the raw 64-byte `r || s`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AuthenticationResponse {
    /// The signature.
    pub response: Bytes,
}

impl AuthenticationResponse {
    /// Builds the 0xAA03 message.
    pub fn to_message(&self) -> Message {
        blob_message(msg::AUTHENTICATION_RESPONSE, &self.response)
    }

    /// Parses a 0xAA03 message.
    pub fn from_message(message: &Message) -> Result<Self, MessageError> {
        parse_blob(message, msg::AUTHENTICATION_RESPONSE).map(|response| Self { response })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn certificate_is_sent_verbatim() {
        let certificate = Bytes::from_static(&[0x30, 0x82, 0x02, 0x5B, 0x06, 0x09]);
        let bytes = AuthenticationCertificate {
            certificate: certificate.clone(),
        }
        .to_message()
        .encode()
        .unwrap();
        assert_eq!(
            bytes.as_ref(),
            hex::decode("40400010aa01000a00003082025b0609").unwrap()
        );
        let parsed =
            AuthenticationCertificate::from_message(&Message::decode(&bytes).unwrap()).unwrap();
        assert_eq!(parsed.certificate, certificate);
    }

    #[test]
    fn challenge_and_response_sizes_match_captures() {
        // A 32-byte challenge makes a 42-byte 0xAA02; a 64-byte response a 74-byte 0xAA03.
        let challenge = AuthenticationChallenge {
            challenge: Bytes::from(vec![0x11; 32]),
        };
        let bytes = challenge.to_message().encode().unwrap();
        assert_eq!(bytes.len(), 42);
        assert_eq!(&bytes[..10], hex::decode("4040002aaa0200240000").unwrap());
        assert_eq!(
            AuthenticationChallenge::from_message(&Message::decode(&bytes).unwrap()),
            Ok(challenge)
        );

        let response = AuthenticationResponse {
            response: Bytes::from(vec![0x22; 64]),
        };
        let bytes = response.to_message().encode().unwrap();
        assert_eq!(bytes.len(), 74);
        assert_eq!(&bytes[..10], hex::decode("4040004aaa0300440000").unwrap());
        assert_eq!(
            AuthenticationResponse::from_message(&Message::decode(&bytes).unwrap()),
            Ok(response)
        );
    }

    #[test]
    fn rejects_wrong_message_and_missing_blob() {
        assert!(matches!(
            AuthenticationChallenge::from_message(&Message::new(0xAA03, vec![])),
            Err(MessageError::WrongMessage { .. })
        ));
        assert!(matches!(
            AuthenticationChallenge::from_message(&Message::new(0xAA02, vec![])),
            Err(MessageError::MissingParam { .. })
        ));
    }
}
