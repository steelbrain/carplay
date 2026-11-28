//! Long-term pairing state: the accessory's Ed25519 identity and paired controllers.

use std::collections::BTreeMap;
use std::sync::Mutex;

use ed25519_dalek::{SigningKey, VerifyingKey};

/// The accessory's long-term pairing identity.
pub struct AccessoryIdentity {
    pairing_id: String,
    signing_key: SigningKey,
}

impl AccessoryIdentity {
    /// Builds an identity from a pairing identifier and a 32-byte Ed25519 seed.
    pub fn new(pairing_id: impl Into<String>, seed: [u8; 32]) -> Self {
        Self {
            pairing_id: pairing_id.into(),
            signing_key: SigningKey::from_bytes(&seed),
        }
    }

    /// The pairing identifier (for AirPlay, the device ID such as `AA:BB:CC:DD:EE:FF`).
    pub fn pairing_id(&self) -> &str {
        &self.pairing_id
    }

    /// The long-term public key (LTPK).
    pub fn public_key(&self) -> VerifyingKey {
        self.signing_key.verifying_key()
    }

    /// The 32-byte Ed25519 seed, for persisting the identity.
    pub fn seed(&self) -> [u8; 32] {
        self.signing_key.to_bytes()
    }

    pub(crate) fn signing_key(&self) -> &SigningKey {
        &self.signing_key
    }
}

impl std::fmt::Debug for AccessoryIdentity {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AccessoryIdentity")
            .field("pairing_id", &self.pairing_id)
            .field("public_key", &hex_short(self.public_key().as_bytes()))
            .finish_non_exhaustive()
    }
}

fn hex_short(bytes: &[u8]) -> String {
    use std::fmt::Write;
    bytes.iter().take(8).fold(String::new(), |mut s, b| {
        let _ = write!(s, "{b:02x}");
        s
    }) + "…"
}

/// A long-term public key's fingerprint for logs: the first 8 bytes of its SHA-256, in hex.
/// Two keys compare by it without either being written out.
pub fn key_fingerprint(public_key: &[u8; 32]) -> String {
    use sha2::{Digest, Sha256};
    use std::fmt::Write;
    Sha256::digest(public_key)
        .iter()
        .take(8)
        .fold(String::new(), |mut s, b| {
            let _ = write!(s, "{b:02x}");
            s
        })
}

/// A controller (iPhone) that completed pair-setup.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ControllerPairing {
    /// The controller's pairing identifier.
    pub id: Vec<u8>,
    /// The controller's long-term Ed25519 public key.
    pub public_key: [u8; 32],
    /// Whether the controller has admin permissions.
    pub admin: bool,
}

/// Persisting a pairing failed.
#[derive(Debug, thiserror::Error)]
#[error("pairing store: {0}")]
pub struct StoreError(pub String);

/// Storage for paired controllers. Implementations must be safe to share across sessions.
pub trait PairingStore: Send + Sync + std::fmt::Debug {
    /// Looks up a controller by pairing identifier.
    fn get(&self, id: &[u8]) -> Option<ControllerPairing>;
    /// Adds or replaces a controller.
    fn put(&self, pairing: ControllerPairing) -> Result<(), StoreError>;
    /// Removes a controller; removing an unknown controller is not an error.
    fn remove(&self, id: &[u8]) -> Result<(), StoreError>;
    /// All paired controllers.
    fn list(&self) -> Vec<ControllerPairing>;
}

/// An in-memory [`PairingStore`].
#[derive(Debug, Default)]
pub struct MemoryPairingStore {
    pairings: Mutex<BTreeMap<Vec<u8>, ControllerPairing>>,
}

impl MemoryPairingStore {
    /// An empty store.
    pub fn new() -> Self {
        Self::default()
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, BTreeMap<Vec<u8>, ControllerPairing>> {
        // A poisoned lock only means another thread panicked mid-update of a plain map;
        // the data is still structurally valid.
        self.pairings
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }
}

impl PairingStore for MemoryPairingStore {
    fn get(&self, id: &[u8]) -> Option<ControllerPairing> {
        self.lock().get(id).cloned()
    }

    fn put(&self, pairing: ControllerPairing) -> Result<(), StoreError> {
        self.lock().insert(pairing.id.clone(), pairing);
        Ok(())
    }

    fn remove(&self, id: &[u8]) -> Result<(), StoreError> {
        self.lock().remove(id);
        Ok(())
    }

    fn list(&self) -> Vec<ControllerPairing> {
        self.lock().values().cloned().collect()
    }
}
