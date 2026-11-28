//! SRP-6a with the 3072-bit group of RFC 5054 and SHA-512, as used by HomeKit pair-setup.
//!
//! The formulas, byte for byte (`|` is concatenation, `PAD` left-pads
//! to the 384-byte length of `N`, `MIN` strips leading zero bytes):
//!
//! ```text
//! k  = H(N | PAD(g))
//! x  = H(s | H(I | ":" | P))
//! v  = g^x mod N
//! B  = (k*v + g^b) mod N
//! u  = H(PAD(A) | PAD(B))
//! S  = (A * v^u)^b mod N
//! K  = H(MIN(S))
//! M1 = H((H(N) xor H(g)) | H(I) | s | MIN(A) | MIN(B) | K)    (H(g) over the 1-byte g)
//! M2 = H(PAD(A) | M1 | K)
//! ```
//!
//! The server re-draws `b` until `B` has a non-zero top byte, so `MIN(B) = PAD(B)` and the
//! sources' disagreement about padding `B` cannot bite. Apple's published SRP test vector is
//! reproduced in the tests.

// Variable names follow the RFC 5054 notation (N, g, k, x, v, b, B, u, S, K).
#![allow(clippy::many_single_char_names)]

use num_bigint::BigUint;
use sha2::{Digest, Sha512};
use subtle::ConstantTimeEq;
use zeroize::Zeroizing;

/// Length in bytes of the group modulus.
pub const MODULUS_LEN: usize = 384;
/// SHA-512 output length.
pub const HASH_LEN: usize = 64;

/// The RFC 5054 / RFC 3526 3072-bit safe prime.
const N_HEX: &str = concat!(
    "FFFFFFFFFFFFFFFFC90FDAA22168C234C4C6628B80DC1CD129024E088A67CC74020BBEA63B139B22514A0879",
    "8E3404DDEF9519B3CD3A431B302B0A6DF25F14374FE1356D6D51C245E485B576625E7EC6F44C42E9A637ED6B",
    "0BFF5CB6F406B7EDEE386BFB5A899FA5AE9F24117C4B1FE649286651ECE45B3DC2007CB8A163BF0598DA4836",
    "1C55D39A69163FA8FD24CF5F83655D23DCA3AD961C62F356208552BB9ED529077096966D670C354E4ABC9804",
    "F1746C08CA18217C32905E462E36CE3BE39E772C180E86039B2783A2EC07A28FB5C55DF06F4C52C9DE2BCBF6",
    "955817183995497CEA956AE515D2261898FA051015728E5A8AAAC42DAD33170D04507A33A85521ABDF1CBA64",
    "ECFB850458DBEF0A8AEA71575D060C7DB3970F85A6E1E4C7ABF5AE8CDB0933D71E8C94E04A25619DCEE3D226",
    "1AD2EE6BF12FFA06D98A0864D87602733EC86A64521F2B18177B200CBBE117577A615D6C770988C0BAD946E2",
    "08E24FA074E5AB3143DB5BFCE0FD108E4B82D120A93AD2CAFFFFFFFFFFFFFFFF",
);
/// The group generator.
const G: u32 = 5;

/// Errors from the SRP exchange.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum SrpError {
    /// The client's public value is zero modulo `N` (a known attack) or oversized.
    #[error("invalid client public key")]
    BadClientPublicKey,
    /// The client's proof does not match: wrong setup code.
    #[error("client proof mismatch")]
    BadClientProof,
}

fn modulus() -> BigUint {
    // The constant is valid hex; a failure here would be a build-time bug caught by tests.
    BigUint::parse_bytes(N_HEX.as_bytes(), 16).unwrap_or_default()
}

fn pad(value: &BigUint) -> Zeroizing<Vec<u8>> {
    let bytes = value.to_bytes_be();
    let mut out = Zeroizing::new(vec![0u8; MODULUS_LEN.saturating_sub(bytes.len())]);
    out.extend_from_slice(&bytes);
    out
}

fn hash(parts: &[&[u8]]) -> [u8; HASH_LEN] {
    let mut hasher = Sha512::new();
    for part in parts {
        hasher.update(part);
    }
    hasher.finalize().into()
}

/// `M1 = H((H(N) xor H(g)) | H(I) | s | MIN(A) | MIN(B) | K)`.
fn client_proof_hash(
    n: &BigUint,
    username: &str,
    salt: &[u8],
    min_a: &[u8],
    min_b: &[u8],
    session_key: &[u8],
) -> [u8; HASH_LEN] {
    let h_n = hash(&[&n.to_bytes_be()]);
    let h_g = hash(&[&BigUint::from(G).to_bytes_be()]);
    let h_ng: Vec<u8> = h_n.iter().zip(h_g.iter()).map(|(x, y)| x ^ y).collect();
    let h_i = hash(&[username.as_bytes()]);
    hash(&[&h_ng, &h_i, salt, min_a, min_b, session_key])
}

/// Computes `x = H(s | H(I ":" P))`.
fn private_key(username: &str, password: &str, salt: &[u8]) -> BigUint {
    let inner = hash(&[username.as_bytes(), b":", password.as_bytes()]);
    BigUint::from_bytes_be(&hash(&[salt, &inner]))
}

/// The password verifier `v = g^x mod N`, which is all the server needs to keep.
pub fn verifier(username: &str, password: &str, salt: &[u8]) -> BigUint {
    BigUint::from(G).modpow(&private_key(username, password, salt), &modulus())
}

/// Server (accessory) side of one SRP exchange.
#[derive(Debug)]
pub struct SrpServer {
    n: BigUint,
    username: String,
    salt: Vec<u8>,
    verifier: BigUint,
    b: BigUint,
    public_b: Vec<u8>,
}

/// Result of verifying the client's proof.
#[derive(Debug)]
pub struct SrpSession {
    /// Shared session key `K` (64 bytes).
    pub session_key: Zeroizing<Vec<u8>>,
    /// Server proof `M2` to send back.
    pub server_proof: [u8; HASH_LEN],
}

impl SrpServer {
    /// Starts an exchange with a secret drawn from `rng`, re-drawing until `B` is a full
    /// 384 bytes wide.
    pub fn generate(
        username: &str,
        password: &str,
        salt: &[u8],
        rng: &mut impl rand_core::CryptoRngCore,
    ) -> Self {
        loop {
            let mut private_b = Zeroizing::new([0u8; 32]);
            rng.fill_bytes(private_b.as_mut());
            let server = Self::new(username, password, salt, private_b.as_ref());
            if server.public_b.first().is_some_and(|&b| b != 0) {
                return server;
            }
        }
    }

    /// Starts an exchange with a fixed secret `b` (at least 32 bytes). Prefer
    /// [`SrpServer::generate`]; this exists for known-answer tests.
    pub fn new(username: &str, password: &str, salt: &[u8], private_b: &[u8]) -> Self {
        let n = modulus();
        let verifier = verifier(username, password, salt);
        let g = BigUint::from(G);
        let k = BigUint::from_bytes_be(&hash(&[&n.to_bytes_be(), &pad(&g)]));
        let b = BigUint::from_bytes_be(private_b);
        let public_b = (k * &verifier + g.modpow(&b, &n)) % &n;
        let public_b = pad(&public_b).to_vec();
        Self {
            n,
            username: username.to_owned(),
            salt: salt.to_vec(),
            verifier,
            b,
            public_b,
        }
    }

    /// The salt `s`.
    pub fn salt(&self) -> &[u8] {
        &self.salt
    }

    /// The server public value `B`, padded to 384 bytes.
    pub fn public_key(&self) -> &[u8] {
        &self.public_b
    }

    /// Verifies the client's public value `A` and proof `M1`, returning the session key and
    /// the server proof `M2`.
    pub fn verify_client(
        &self,
        client_public: &[u8],
        client_proof: &[u8],
    ) -> Result<SrpSession, SrpError> {
        if client_public.len() > MODULUS_LEN {
            return Err(SrpError::BadClientPublicKey);
        }
        let a = BigUint::from_bytes_be(client_public);
        if (&a % &self.n) == BigUint::ZERO {
            return Err(SrpError::BadClientPublicKey);
        }
        let padded_a = pad(&a);
        let u = BigUint::from_bytes_be(&hash(&[&padded_a, &self.public_b]));
        let s = Zeroizing::new(
            (&a * self.verifier.modpow(&u, &self.n))
                .modpow(&self.b, &self.n)
                .to_bytes_be(),
        );
        let session_key = Zeroizing::new(hash(&[&s]).to_vec());

        let expected = client_proof_hash(
            &self.n,
            &self.username,
            &self.salt,
            &a.to_bytes_be(),
            &BigUint::from_bytes_be(&self.public_b).to_bytes_be(),
            &session_key,
        );
        if !bool::from(expected.ct_eq(client_proof)) {
            return Err(SrpError::BadClientProof);
        }
        let server_proof = hash(&[&padded_a, &expected, &session_key]);
        Ok(SrpSession {
            session_key,
            server_proof,
        })
    }
}

/// Client side, used by the simulator and tests.
#[derive(Debug)]
pub struct SrpClient {
    n: BigUint,
    a: BigUint,
    public_a: Vec<u8>,
}

/// What the client sends in M3 and what it expects back.
#[derive(Debug)]
pub struct SrpClientProof {
    /// Client proof `M1`.
    pub proof: [u8; HASH_LEN],
    /// Expected server proof `M2`.
    pub expected_server_proof: [u8; HASH_LEN],
    /// Shared session key `K`.
    pub session_key: Zeroizing<Vec<u8>>,
}

impl SrpClient {
    /// Starts an exchange. `private_a` must be at least 32 random bytes.
    pub fn new(private_a: &[u8]) -> Self {
        let n = modulus();
        let a = BigUint::from_bytes_be(private_a);
        let public_a = pad(&BigUint::from(G).modpow(&a, &n)).to_vec();
        Self { n, a, public_a }
    }

    /// The client public value `A`, padded to 384 bytes.
    pub fn public_key(&self) -> &[u8] {
        &self.public_a
    }

    /// Computes the proof from the server's salt and `B`.
    pub fn prove(
        &self,
        username: &str,
        password: &str,
        salt: &[u8],
        server_public: &[u8],
    ) -> SrpClientProof {
        let g = BigUint::from(G);
        let b = BigUint::from_bytes_be(server_public);
        let k = BigUint::from_bytes_be(&hash(&[&self.n.to_bytes_be(), &pad(&g)]));
        let u = BigUint::from_bytes_be(&hash(&[&self.public_a, &pad(&b)]));
        let x = private_key(username, password, salt);
        let kv = (k * g.modpow(&x, &self.n)) % &self.n;
        // (B - k*g^x) mod N, kept non-negative.
        let base = (&b + &self.n - kv) % &self.n;
        let s = Zeroizing::new(base.modpow(&(&self.a + u * x), &self.n).to_bytes_be());
        let session_key = Zeroizing::new(hash(&[&s]).to_vec());

        let proof = client_proof_hash(
            &self.n,
            username,
            salt,
            &BigUint::from_bytes_be(&self.public_a).to_bytes_be(),
            &b.to_bytes_be(),
            &session_key,
        );
        let expected_server_proof = hash(&[&self.public_a, &proof, &session_key]);
        SrpClientProof {
            proof,
            expected_server_proof,
            session_key,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn modulus_is_3072_bits() {
        assert_eq!(modulus().bits(), 3072);
    }

    /// Apple's SRP-6a test vector for HomeKit, 3072-bit / SHA-512.
    #[test]
    fn reproduces_apple_test_vector() {
        let salt = hex::decode("beb25379d1a8581eb5a727673a2441ee").unwrap();
        let b = hex::decode("e487cb59d31ac550471e81f00f6928e01dda08e974a004f49e61f5d105284d20")
            .unwrap();
        let server = SrpServer::new("alice", "password123", &salt, &b);
        assert_eq!(
            hex::encode(pad(&server.verifier).as_slice()),
            "9b5e061701ea7aeb39cf6e3519655a853cf94c75caf2555ef1faf759bb79cb477014e04a88d68ffc05323891d4c205b8de81c2f203d8fad1b24d2c109737f1bebbd71f912447c4a03c26b9fad8edb3e780778e302529ed1ee138ccfc36d4ba313cc48b14ea8c22a0186b222e655f2df5603fd75df76b3b08ff8950069add03a754ee4ae88587cce1bfde36794dbae4592b7b904f442b041cb17aebad1e3aebe3cbe99de65f4bb1fa00b0e7af06863db53b02254ec66e781e3b62a8212c86beb0d50b5ba6d0b478d8c4e9bbcec21765326fbd14058d2bbde2c33045f03873e53948d78b794f0790e48c36aed6e880f557427b2fc06db5e1e2e1d7e661ac482d18e528d7295ef7437295ff1a72d402771713f16876dd050ae5b7ad53ccb90855c93956648358adfd966422f52498732d68d1d7fbef10d78034ab8dcb6f0fcf885cc2b2ea2c3e6ac86609ea058a9da8cc63531dc915414df568b09482ddac1954dec7eb714f6ff7d44cd5b86f6bd115810930637c01d0f6013bc9740fa2c633ba89"
        );
        assert_eq!(
            hex::encode(server.public_key()),
            "40f57088a482d4c7733384fe0d301fddca9080ad7d4f6fdf09a01006c3cb6d562e41639ae8fa21de3b5dba7585b275589bdb279863c562807b2b99083cd1429cdbe89e25bfbd7e3cad3173b2e3c5a0b174da6d5391e6a06e465f037a4006254839a56bf76da84b1c94e0ae208576156fe5c140a4ba4ffc9e38c3b07b88845fc6f7ddda93381fe0ca6084c4cd2d336e5451c464ccb6ec65e7d16e548a273e826284af2559b6264274215960fff47bdd63d3aff064d6137af769661c9d4fee47382603c88eaa0980581d07758461b777e4356dda5835198b51feea308d70f75450b71675c08c7d8302fd7539dd1ff2a11cb4258aa70d234436aa42b6a0615f3f915d55cc3b966b2716b36e4d1a06ce5e5d2ea3bee5a1270e8751da45b60b997b0ffdb0f9962fee4f03bee780ba0a845b1d9271421783ae6601a61ea2e342e4f2e8bc935a409ead19f221bd1b74e2964dd19fc845f60efc09338b60b6b256d8cac889cca306cc370a0b18c8b886e95da0af5235fef4393020d2b7f3056904759042"
        );
        let a = hex::decode("fab6f5d2615d1e323512e7991cc37443f487da604ca8c9230fcb04e541dce6280b27ca4680b0374f179dc3bdc7553fe62459798c701ad864a91390a28c93b644adbf9c00745b942b79f9012a21b9b78782319d83a1f8362866fbd6f46bfc0ddb2e1ab6e4b45a9906b82e37f05d6f97f6a3eb6e182079759c4f6847837b62321ac1b4fa68641fcb4bb98dd697a0c73641385f4bab25b793584cc39fc8d48d4bd867a9a3c10f8ea12170268e34fe3bbe6ff89998d60da2f3e4283cbec1393d52af724a57230c604e9fbce583d7613e6bffd67596ad121a8707eec46944957033686a155f644d5c5863b48f61bdbf19a53eab6dad0a186b8c152e5f5d8cad4b0ef8aa4ea5008834c3cd342e5e0f167ad04592cd8bd279639398ef9e114dfaaab919e14e850989224ddd98576d79385d2210902e9f9b1f2d86cfa47ee244635465f71058421a0184be51dd10cc9d079e6f1604e7aa9b7cf7883c7d4ce12b06ebe16081e23f27a231d18432d7d1bb55c28ae21ffcf005f57528d15a88881bb3bbb7fe").unwrap();
        let m1 = hex::decode("5f7c14ab57ed0e94fd1d78c6b4dd09ed7e340b7e05d419a9fd760f6b35e523d1310777a1ae1d2826f596f3a85116cc457c7c964d4f44ded5559da818c88b617f").unwrap();
        let session = server.verify_client(&a, &m1).expect("Apple's M1 verifies");
        assert_eq!(
            hex::encode(session.session_key.as_slice()),
            "5cbc219db052138ee1148c71cd4498963d682549ce91ca24f098468f06015beb6af245c2093f98c3651bca83ab8cab2b580bbf02184fefdf26142f73df95ac50"
        );
        assert_eq!(
            hex::encode(session.server_proof),
            "2fa0e81f5cb73b88fa0964270f321dd641f2227a5d805c40f1bfe96aaf6a19ffce8e23287965a39eab9d5a02215f89e128177ed2c4f103e655a045531bcbf7ad"
        );
    }

    #[test]
    fn generated_public_key_is_full_width() {
        let mut rng = rand_core::OsRng;
        for _ in 0..8 {
            let server = SrpServer::generate("Pair-Setup", "3939", &[7; 16], &mut rng);
            assert_eq!(server.public_key().len(), MODULUS_LEN);
            assert_ne!(server.public_key()[0], 0);
        }
    }

    #[test]
    fn client_and_server_agree() {
        let salt = [0x11u8; 16];
        let server = SrpServer::new("Pair-Setup", "3939", &salt, &[0x22; 32]);
        let client = SrpClient::new(&[0x33; 32]);
        assert_eq!(server.public_key().len(), MODULUS_LEN);
        let proof = client.prove("Pair-Setup", "3939", &salt, server.public_key());
        let session = server
            .verify_client(client.public_key(), &proof.proof)
            .expect("proof accepted");
        assert_eq!(*session.session_key, *proof.session_key);
        assert_eq!(session.server_proof, proof.expected_server_proof);
    }

    #[test]
    fn wrong_password_is_rejected() {
        let salt = [0x44u8; 16];
        let server = SrpServer::new("Pair-Setup", "3939", &salt, &[0x55; 32]);
        let client = SrpClient::new(&[0x66; 32]);
        let proof = client.prove("Pair-Setup", "0000", &salt, server.public_key());
        assert_eq!(
            server
                .verify_client(client.public_key(), &proof.proof)
                .unwrap_err(),
            SrpError::BadClientProof
        );
    }

    #[test]
    fn zero_public_key_is_rejected() {
        let server = SrpServer::new("Pair-Setup", "3939", &[0; 16], &[1; 32]);
        let n = pad(&modulus()).to_vec();
        for bad in [vec![0u8; MODULUS_LEN], n] {
            assert_eq!(
                server.verify_client(&bad, &[0; 64]).unwrap_err(),
                SrpError::BadClientPublicKey
            );
        }
    }
}
