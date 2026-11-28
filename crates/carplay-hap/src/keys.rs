//! Session key derivation after pair-verify.
//!
//! Every key is `HKDF-SHA512(shared, salt, info)` truncated to 32 bytes, where `shared` is the
//! raw X25519 output of pair-verify. Names are from the iPhone's point of view ("write" is
//! what the iPhone writes), so the receiver decrypts with the write key on the control
//! channel. The events channel is the other way round because the receiver initiates the
//! requests on it.

use zeroize::Zeroizing;

use crate::crypto::hkdf_sha512;

/// A pair of directional keys.
#[derive(Debug)]
pub struct ChannelKeys {
    /// Key for data the receiver decrypts.
    pub decrypt: Zeroizing<[u8; 32]>,
    /// Key for data the receiver encrypts.
    pub encrypt: Zeroizing<[u8; 32]>,
}

/// Keys for the RTSP control connection.
pub fn control(shared: &[u8]) -> ChannelKeys {
    ChannelKeys {
        decrypt: hkdf_sha512(shared, b"Control-Salt", b"Control-Write-Encryption-Key"),
        encrypt: hkdf_sha512(shared, b"Control-Salt", b"Control-Read-Encryption-Key"),
    }
}

/// Keys for the events connection (the iPhone connects to the receiver's `eventPort`; the
/// receiver sends requests on it).
pub fn events(shared: &[u8]) -> ChannelKeys {
    ChannelKeys {
        decrypt: hkdf_sha512(shared, b"Events-Salt", b"Events-Read-Encryption-Key"),
        encrypt: hkdf_sha512(shared, b"Events-Salt", b"Events-Write-Encryption-Key"),
    }
}

/// Keys for a data stream identified by `stream_id` (`streamConnectionID` for screen and
/// audio, `seed` for type-130 data streams). The identifier is printed as an unsigned decimal
/// in the salt, so negative plist integers must be reinterpreted as `u64` by the caller.
pub fn data_stream(shared: &[u8], stream_id: u64) -> ChannelKeys {
    let salt = format!("DataStream-Salt{stream_id}");
    ChannelKeys {
        decrypt: hkdf_sha512(shared, salt.as_bytes(), b"DataStream-Output-Encryption-Key"),
        encrypt: hkdf_sha512(shared, salt.as_bytes(), b"DataStream-Input-Encryption-Key"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// SRP K from Apple's SRP test vector, used as a stand-in shared secret; the expected
    /// outputs were computed with an independent HKDF implementation.
    const IKM: &str = "5cbc219db052138ee1148c71cd4498963d682549ce91ca24f098468f06015beb6af245c2093f98c3651bca83ab8cab2b580bbf02184fefdf26142f73df95ac50";

    #[test]
    fn derives_expected_control_and_event_keys() {
        let ikm = hex::decode(IKM).unwrap();
        let control = control(&ikm);
        assert_eq!(
            hex::encode(control.decrypt.as_ref()),
            "e4ae7f784030893fcd0345eaf0b433651afe78fe541591a1ecfa1a5d4caf196c"
        );
        assert_eq!(
            hex::encode(control.encrypt.as_ref()),
            "658e314382c90c4c2ea97303aaff9e41e570647f42ca80461e1e6bd1e3af3ea6"
        );
        let events = events(&ikm);
        assert_eq!(
            hex::encode(events.encrypt.as_ref()),
            "db3532c3b1378bb2c5272ca1b74e1de51e824befa77ef54ae247255ea3d03395"
        );
        assert_eq!(
            hex::encode(events.decrypt.as_ref()),
            "48fa62bcbaa37487d03b6ab23387d8fa6e5e18b0e7680e795647482ba22abc16"
        );
    }

    #[test]
    fn derives_expected_data_stream_keys() {
        let ikm = hex::decode(IKM).unwrap();
        // A negative plist integer reinterpreted as u64.
        let id = (-3_431_997_079_003_895_594_i64).cast_unsigned();
        assert_eq!(id, 15_014_746_994_705_656_022);
        let keys = data_stream(&ikm, id);
        assert_eq!(
            hex::encode(keys.decrypt.as_ref()),
            "63643d03f96f77f653981ad985d4f5b8f6469493710a61c567a09e3af5dd01d6"
        );
        assert_eq!(
            hex::encode(keys.encrypt.as_ref()),
            "5e4a27c4d957fd57eff3b613b0ee444ab8ee0d144deeb4aee7575bfbed64d8cf"
        );
    }
}
