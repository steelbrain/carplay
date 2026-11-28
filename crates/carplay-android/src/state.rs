//! Persistent state: the receiver's pairing identity, paired phones, known iPhones'
//! Bluetooth addresses, and the AirPlay device ID used when Android hides the Wi-Fi MAC.
//!
//! Adapted from `crates/carplay/src/state.rs` (the Linux receiver keeps a generated Wi-Fi
//! passphrase there; on Android the app's settings hold it). Everything lives in one TOML
//! file, `state.toml`, in a directory under the app's private files. It holds a private key,
//! so the directory is created `0700` and the file is written `0600`, atomically (write to a
//! temporary file, then rename).

use std::fmt::Write as _;
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use anyhow::{Context as _, Result, bail};
use carplay_airplay::info::MacAddress;
use carplay_hap::{AccessoryIdentity, ControllerPairing, PairingStore, StoreError};
use rand_core::{OsRng, RngCore};
use serde::{Deserialize, Serialize};
use sha2::{Digest as _, Sha256};
use zeroize::Zeroizing;

/// File name inside the state directory.
pub const STATE_FILE_NAME: &str = "state.toml";

/// How many iPhones to remember for reconnecting over Bluetooth.
const MAX_REMEMBERED_PHONES: usize = 8;

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct StateFile {
    /// The `pi` UUID; also the pairing identifier in pair-setup and pair-verify.
    pairing_id: String,
    /// Hex Ed25519 seed of the receiver's long-term pairing key.
    accessory_seed: String,
    /// A locally administered MAC, `AA:BB:CC:DD:EE:FF`: the AirPlay device ID when Android
    /// does not reveal the access point's own address.
    #[serde(default = "random_device_id")]
    device_id: String,
    /// Phones that completed pair-setup.
    #[serde(default)]
    controllers: Vec<StoredController>,
    /// iPhones seen over Bluetooth, most recent first.
    #[serde(default)]
    phones: Vec<KnownPhone>,
    /// The Bluetooth address phones are given, once chosen (see [`State::bluetooth_address`]).
    #[serde(default)]
    bluetooth_address: Option<StoredBluetoothAddress>,
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct StoredBluetoothAddress {
    /// `AA:BB:CC:DD:EE:FF`.
    address: String,
    /// This device's own address (else a pseudo-address).
    real: bool,
}

/// Which Bluetooth address the receiver gives phones.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BluetoothAddressKind {
    /// This device's address, as Android revealed it.
    Real,
    /// Derived from the receiver's pairing identity, because Android hides the real one.
    Pseudo,
}

impl BluetoothAddressKind {
    /// `real` or `pseudo`, for logs and the metadata document.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Real => "real",
            Self::Pseudo => "pseudo",
        }
    }
}

/// A stable stand-in for this device's Bluetooth address: six bytes of a hash of the
/// receiver's long-term public key, locally administered and unicast, so never all zeros and
/// never a vendor's address.
pub fn pseudo_bluetooth_address(identity: &AccessoryIdentity) -> MacAddress {
    let mut hash = Sha256::new();
    hash.update(b"carplay-android bluetooth address\0");
    hash.update(identity.public_key().to_bytes());
    let digest = hash.finalize();
    let mut bytes = [0u8; 6];
    bytes.copy_from_slice(&digest[..6]);
    bytes[0] = (bytes[0] | 0x02) & !0x01;
    MacAddress(bytes)
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct StoredController {
    id: String,
    public_key: String,
    admin: bool,
}

/// An iPhone this receiver has talked to over Bluetooth.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct KnownPhone {
    /// Bluetooth address, `AA:BB:CC:DD:EE:FF`.
    pub bluetooth_address: String,
    /// Name as last reported, if any.
    #[serde(default)]
    pub name: Option<String>,
    /// The phone's CarPlay pairing identifier (its entry in `controllers`), once a session
    /// has tied the two together.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pairing_id: Option<String>,
}

/// The state directory, loaded.
pub struct State {
    path: PathBuf,
    file: Mutex<StateFile>,
}

impl std::fmt::Debug for State {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("State")
            .field("path", &self.path)
            .finish_non_exhaustive()
    }
}

impl State {
    /// Opens the state in `dir`, creating the directory and a fresh identity if needed.
    pub fn open(dir: &Path) -> Result<Self> {
        create_private_dir(dir)?;
        let path = dir.join(STATE_FILE_NAME);
        let file = if path.exists() {
            let text = Zeroizing::new(
                std::fs::read_to_string(&path)
                    .with_context(|| format!("reading {}", path.display()))?,
            );
            let file: StateFile =
                toml::from_str(&text).with_context(|| format!("parsing {}", path.display()))?;
            parse_seed(&file.accessory_seed)
                .with_context(|| format!("{}: accessory_seed", path.display()))?;
            file
        } else {
            let file = StateFile::generate();
            write_private(&path, &file)?;
            tracing::info!("created a new receiver identity");
            file
        };
        Ok(Self {
            path,
            file: Mutex::new(file),
        })
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, StateFile> {
        // The file is plain data; a panic mid-update cannot leave it structurally invalid.
        self.file
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    fn update<T>(&self, change: impl FnOnce(&mut StateFile) -> T) -> Result<T> {
        let mut file = self.lock();
        let mut next = file.clone();
        let out = change(&mut next);
        write_private(&self.path, &next)?;
        *file = next;
        Ok(out)
    }

    /// The receiver's long-term pairing identity.
    pub fn accessory_identity(&self) -> AccessoryIdentity {
        let file = self.lock();
        // Validated in `open`.
        let seed = parse_seed(&file.accessory_seed).unwrap_or_default();
        AccessoryIdentity::new(file.pairing_id.clone(), *seed)
    }

    /// The stored AirPlay device ID (a locally administered MAC).
    pub fn device_id(&self) -> String {
        self.lock().device_id.clone()
    }

    /// iPhones seen over Bluetooth, most recent first.
    pub fn known_phones(&self) -> Vec<KnownPhone> {
        self.lock().phones.clone()
    }

    /// Records an iPhone as the most recently seen one.
    pub fn remember_phone(&self, bluetooth_address: &str, name: Option<&str>) -> Result<()> {
        let address = bluetooth_address.to_ascii_uppercase();
        {
            let file = self.lock();
            if let Some(first) = file.phones.first()
                && first.bluetooth_address == address
                && (name.is_none() || first.name.as_deref() == name)
            {
                return Ok(());
            }
        }
        self.update(|file| {
            let previous = file
                .phones
                .iter()
                .position(|p| p.bluetooth_address == address)
                .map(|i| file.phones.remove(i));
            let (old_name, pairing_id) = previous.map_or((None, None), |p| (p.name, p.pairing_id));
            let name = name.map(str::to_owned).or(old_name);
            file.phones.insert(
                0,
                KnownPhone {
                    bluetooth_address: address,
                    name,
                    pairing_id,
                },
            );
            file.phones.truncate(MAX_REMEMBERED_PHONES);
        })
    }

    /// Ties a known phone to its CarPlay pairing identifier, so forgetting the phone also
    /// removes its pairing. Does nothing for a phone this state does not know.
    pub fn link_pairing(&self, bluetooth_address: &str, pairing_id: &str) -> Result<()> {
        let address = bluetooth_address.to_ascii_uppercase();
        let known =
            self.lock().phones.iter().any(|p| {
                p.bluetooth_address == address && p.pairing_id.as_deref() != Some(pairing_id)
            });
        if !known {
            return Ok(());
        }
        self.update(|file| {
            for phone in &mut file.phones {
                if phone.bluetooth_address == address {
                    phone.pairing_id = Some(pairing_id.to_owned());
                } else if phone.pairing_id.as_deref() == Some(pairing_id) {
                    // One pairing belongs to one phone.
                    phone.pairing_id = None;
                }
            }
        })
    }

    /// Whether a CarPlay pairing with this identifier is stored.
    pub fn has_pairing(&self, pairing_id: &str) -> bool {
        self.lock().controllers.iter().any(|c| c.id == pairing_id)
    }

    /// Forgets one phone: its entry, and the CarPlay pairing tied to it. Returns whether a
    /// pairing was removed.
    pub fn forget_phone(&self, bluetooth_address: &str) -> Result<bool> {
        let address = bluetooth_address.to_ascii_uppercase();
        self.update(|file| {
            let pairing = file
                .phones
                .iter()
                .find(|p| p.bluetooth_address == address)
                .and_then(|p| p.pairing_id.clone());
            file.phones.retain(|p| p.bluetooth_address != address);
            let before = file.controllers.len();
            if let Some(id) = &pairing {
                file.controllers.retain(|c| &c.id != id);
            }
            file.controllers.len() != before
        })
    }

    /// Forgets every paired and known phone (the receiver identity is kept).
    pub fn forget_phones(&self) -> Result<()> {
        self.update(|file| {
            file.controllers.clear();
            file.phones.clear();
        })
    }

    /// Number of phones that completed pair-setup.
    pub fn paired_count(&self) -> usize {
        self.lock().controllers.len()
    }

    /// The Bluetooth address to give phones (iAP2 identification and `/info`), never zeros.
    ///
    /// `real` is this device's address when Android revealed it. The first choice is stored:
    /// the real address if known, else [`pseudo_bluetooth_address`]. Later a real address
    /// replaces the stored one only while no phone has paired (no pair-setup and no iPhone
    /// seen over Bluetooth), so a phone never sees two addresses for one receiver.
    pub fn bluetooth_address(
        &self,
        real: Option<MacAddress>,
    ) -> Result<(MacAddress, BluetoothAddressKind)> {
        let (chosen, changed) = {
            let file = self.lock();
            let locked = !file.controllers.is_empty() || !file.phones.is_empty();
            let stored = file.bluetooth_address.as_ref().and_then(|s| {
                let kind = if s.real {
                    BluetoothAddressKind::Real
                } else {
                    BluetoothAddressKind::Pseudo
                };
                s.address.parse::<MacAddress>().ok().map(|a| (a, kind))
            });
            match (stored, real) {
                (Some(stored), Some(real)) if !locked && stored.0 != real => {
                    ((real, BluetoothAddressKind::Real), true)
                }
                (Some(stored), _) => (stored, false),
                (None, Some(real)) => ((real, BluetoothAddressKind::Real), true),
                (None, None) => {
                    let seed = parse_seed(&file.accessory_seed).unwrap_or_default();
                    let identity = AccessoryIdentity::new(file.pairing_id.clone(), *seed);
                    (
                        (
                            pseudo_bluetooth_address(&identity),
                            BluetoothAddressKind::Pseudo,
                        ),
                        true,
                    )
                }
            }
        };
        if changed {
            let (address, kind) = chosen;
            self.update(|file| {
                file.bluetooth_address = Some(StoredBluetoothAddress {
                    address: address.to_string(),
                    real: kind == BluetoothAddressKind::Real,
                });
            })?;
        }
        Ok(chosen)
    }
}

impl PairingStore for State {
    fn get(&self, id: &[u8]) -> Option<ControllerPairing> {
        let id = String::from_utf8_lossy(id);
        self.lock()
            .controllers
            .iter()
            .find(|c| c.id == id)
            .and_then(StoredController::to_pairing)
    }

    fn put(&self, pairing: ControllerPairing) -> Result<(), StoreError> {
        let Ok(id) = String::from_utf8(pairing.id.clone()) else {
            return Err(StoreError("pairing identifier is not UTF-8".into()));
        };
        let stored = StoredController {
            id,
            public_key: hex(&pairing.public_key),
            admin: pairing.admin,
        };
        self.update(|file| {
            file.controllers.retain(|c| c.id != stored.id);
            file.controllers.push(stored);
        })
        .map_err(|err| StoreError(format!("{err:#}")))
    }

    fn remove(&self, id: &[u8]) -> Result<(), StoreError> {
        let id = String::from_utf8_lossy(id).into_owned();
        self.update(|file| file.controllers.retain(|c| c.id != id))
            .map_err(|err| StoreError(format!("{err:#}")))
    }

    fn list(&self) -> Vec<ControllerPairing> {
        self.lock()
            .controllers
            .iter()
            .filter_map(StoredController::to_pairing)
            .collect()
    }
}

impl StoredController {
    fn to_pairing(&self) -> Option<ControllerPairing> {
        let key = unhex(&self.public_key)?;
        Some(ControllerPairing {
            id: self.id.clone().into_bytes(),
            public_key: key.try_into().ok()?,
            admin: self.admin,
        })
    }
}

impl StateFile {
    fn generate() -> Self {
        let mut seed = Zeroizing::new([0u8; 32]);
        OsRng.fill_bytes(seed.as_mut());
        Self {
            pairing_id: random_uuid(),
            accessory_seed: hex(seed.as_ref()),
            device_id: random_device_id(),
            controllers: Vec::new(),
            phones: Vec::new(),
            bluetooth_address: None,
        }
    }
}

fn parse_seed(text: &str) -> Result<Zeroizing<[u8; 32]>> {
    let bytes = Zeroizing::new(unhex(text).context("not hex")?);
    let mut seed = Zeroizing::new([0u8; 32]);
    if bytes.len() != 32 {
        bail!("expected 32 bytes, got {}", bytes.len());
    }
    seed.copy_from_slice(&bytes);
    Ok(seed)
}

/// A random (version 4) UUID, upper-case like Apple's.
pub fn random_uuid() -> String {
    let mut b = [0u8; 16];
    OsRng.fill_bytes(&mut b);
    b[6] = (b[6] & 0x0F) | 0x40;
    b[8] = (b[8] & 0x3F) | 0x80;
    let h = hex(&b).to_ascii_uppercase();
    format!(
        "{}-{}-{}-{}-{}",
        &h[0..8],
        &h[8..12],
        &h[12..16],
        &h[16..20],
        &h[20..32]
    )
}

/// A random locally administered unicast MAC address.
fn random_device_id() -> String {
    let mut b = [0u8; 6];
    OsRng.fill_bytes(&mut b);
    b[0] = (b[0] & 0xFC) | 0x02;
    b.iter()
        .map(|x| format!("{x:02X}"))
        .collect::<Vec<_>>()
        .join(":")
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().fold(String::new(), |mut s, b| {
        let _ = write!(s, "{b:02x}");
        s
    })
}

fn unhex(text: &str) -> Option<Vec<u8>> {
    let text = text.trim();
    if !text.len().is_multiple_of(2) {
        return None;
    }
    (0..text.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(text.get(i..i + 2)?, 16).ok())
        .collect()
}

#[cfg(unix)]
fn create_private_dir(dir: &Path) -> Result<()> {
    use std::os::unix::fs::{DirBuilderExt as _, PermissionsExt as _};
    if !dir.exists() {
        std::fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(dir)
            .with_context(|| format!("creating {}", dir.display()))?;
    }
    let mode = std::fs::metadata(dir)
        .with_context(|| format!("reading {}", dir.display()))?
        .permissions()
        .mode();
    if mode & 0o077 != 0 {
        std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700))
            .with_context(|| format!("restricting {}", dir.display()))?;
    }
    Ok(())
}

#[cfg(not(unix))]
fn create_private_dir(dir: &Path) -> Result<()> {
    std::fs::create_dir_all(dir).with_context(|| format!("creating {}", dir.display()))
}

fn write_private(path: &Path, file: &StateFile) -> Result<()> {
    let text = Zeroizing::new(toml::to_string_pretty(file).context("serializing state")?);
    let tmp = path.with_extension("toml.tmp");
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create(true).truncate(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    let mut out = options
        .open(&tmp)
        .with_context(|| format!("writing {}", tmp.display()))?;
    out.write_all(b"# Receiver pairing state. Contains a private key; keep it private.\n")?;
    out.write_all(text.as_bytes())?;
    out.sync_all()?;
    drop(out);
    std::fs::rename(&tmp, path).with_context(|| format!("replacing {}", path.display()))?;
    Ok(())
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    pub(crate) fn temp_dir(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("carplay-android-{name}-{}", random_uuid()));
        let _ = std::fs::remove_dir_all(&dir);
        dir
    }

    #[test]
    fn identity_and_device_id_persist_across_opens() {
        let dir = temp_dir("persist");
        let first = State::open(&dir).unwrap();
        let identity = first.accessory_identity();
        let device_id = first.device_id();
        let mac: MacAddress = device_id.parse().unwrap();
        assert_eq!(mac.0[0] & 0x03, 0x02, "locally administered unicast");
        drop(first);
        let second = State::open(&dir).unwrap();
        assert_eq!(second.accessory_identity().seed(), identity.seed());
        assert_eq!(second.device_id(), device_id);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            let mode = std::fs::metadata(dir.join(STATE_FILE_NAME))
                .unwrap()
                .permissions()
                .mode();
            assert_eq!(mode & 0o777, 0o600);
        }
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn pairings_round_trip_and_forget() {
        let dir = temp_dir("pairings");
        let state = State::open(&dir).unwrap();
        let pairing = ControllerPairing {
            id: b"8E2F6B1C-4D3A-4F5E-9B7C-1A2D3E4F5A6B".to_vec(),
            public_key: [9; 32],
            admin: true,
        };
        state.put(pairing.clone()).unwrap();
        state
            .remember_phone("aa:bb:cc:dd:ee:01", Some("Phone"))
            .unwrap();
        drop(state);
        let state = State::open(&dir).unwrap();
        assert_eq!(state.get(&pairing.id), Some(pairing));
        assert_eq!(
            state.known_phones()[0].bluetooth_address,
            "AA:BB:CC:DD:EE:01"
        );
        state.forget_phones().unwrap();
        assert_eq!(state.paired_count(), 0);
        assert_eq!(state.known_phones(), Vec::new());
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn forgetting_one_phone_removes_its_pairing() {
        let dir = temp_dir("forget-one");
        let state = State::open(&dir).unwrap();
        let pairing = |id: &str| ControllerPairing {
            id: id.as_bytes().to_vec(),
            public_key: [7; 32],
            admin: true,
        };
        state.put(pairing("PHONE-A")).unwrap();
        state.put(pairing("PHONE-B")).unwrap();
        state
            .remember_phone("aa:aa:aa:aa:aa:01", Some("A"))
            .unwrap();
        state
            .remember_phone("aa:aa:aa:aa:aa:02", Some("B"))
            .unwrap();
        state.link_pairing("AA:AA:AA:AA:AA:01", "PHONE-A").unwrap();
        // Unknown phones are not added by linking.
        state.link_pairing("AA:AA:AA:AA:AA:09", "PHONE-B").unwrap();
        assert_eq!(state.known_phones().len(), 2);
        // Remembering again keeps the link.
        state.remember_phone("aa:aa:aa:aa:aa:01", None).unwrap();
        assert!(state.has_pairing("PHONE-A"));
        drop(state);
        let state = State::open(&dir).unwrap();
        assert_eq!(
            state.known_phones()[0].pairing_id.as_deref(),
            Some("PHONE-A")
        );
        assert!(state.forget_phone("aa:aa:aa:aa:aa:01").unwrap());
        assert!(!state.has_pairing("PHONE-A"));
        assert!(state.has_pairing("PHONE-B"));
        let phones = state.known_phones();
        assert_eq!(phones.len(), 1);
        assert_eq!(phones[0].name.as_deref(), Some("B"));
        // A phone with no linked pairing: only its entry goes.
        assert!(!state.forget_phone("AA:AA:AA:AA:AA:02").unwrap());
        assert!(state.has_pairing("PHONE-B"));
        assert_eq!(state.known_phones(), Vec::new());
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn phones_are_most_recent_first_and_bounded() {
        let dir = temp_dir("phones");
        let state = State::open(&dir).unwrap();
        for i in 0..10u8 {
            state
                .remember_phone(&format!("aa:bb:cc:dd:ee:{i:02x}"), None)
                .unwrap();
        }
        state
            .remember_phone("AA:BB:CC:DD:EE:05", Some("Phone"))
            .unwrap();
        let phones = state.known_phones();
        assert_eq!(phones.len(), MAX_REMEMBERED_PHONES);
        assert_eq!(phones[0].bluetooth_address, "AA:BB:CC:DD:EE:05");
        assert_eq!(phones[1].bluetooth_address, "AA:BB:CC:DD:EE:09");
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn pseudo_address_is_stable_locally_administered_and_unicast() {
        for seed in [[0u8; 32], [0xFF; 32], [7; 32]] {
            let identity = AccessoryIdentity::new("id", seed);
            let address = pseudo_bluetooth_address(&identity);
            assert_eq!(address, pseudo_bluetooth_address(&identity));
            assert_eq!(address.0[0] & 0x02, 0x02, "locally administered");
            assert_eq!(address.0[0] & 0x01, 0x00, "unicast");
            assert_ne!(address.0, [0; 6]);
        }
        let a = AccessoryIdentity::new("id", [1; 32]);
        let b = AccessoryIdentity::new("id", [2; 32]);
        assert_ne!(pseudo_bluetooth_address(&a), pseudo_bluetooth_address(&b));

        // Chosen once, stored, and the same after reopening.
        let dir = temp_dir("pseudo");
        let state = State::open(&dir).unwrap();
        let (address, kind) = state.bluetooth_address(None).unwrap();
        assert_eq!(kind, BluetoothAddressKind::Pseudo);
        assert_eq!(
            address,
            pseudo_bluetooth_address(&state.accessory_identity())
        );
        drop(state);
        let state = State::open(&dir).unwrap();
        assert_eq!(
            state.bluetooth_address(None).unwrap(),
            (address, BluetoothAddressKind::Pseudo)
        );
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn real_address_replaces_pseudo_only_until_a_phone_pairs() {
        let real: MacAddress = "F0:99:B6:12:34:56".parse().unwrap();
        let other: MacAddress = "F0:99:B6:65:43:21".parse().unwrap();
        let dir = temp_dir("lock");
        let state = State::open(&dir).unwrap();
        let (pseudo, _) = state.bluetooth_address(None).unwrap();

        // Nothing paired yet: the real address wins as soon as it is known, and stays.
        assert_eq!(
            state.bluetooth_address(Some(real)).unwrap(),
            (real, BluetoothAddressKind::Real)
        );
        assert_eq!(
            state.bluetooth_address(None).unwrap(),
            (real, BluetoothAddressKind::Real)
        );
        drop(state);
        let state = State::open(&dir).unwrap();
        assert_eq!(state.bluetooth_address(None).unwrap().0, real);

        // After forgetting, back to an unpaired receiver: pseudo stays pseudo until a real
        // address arrives, but a phone seen over Bluetooth locks whatever is stored.
        state.forget_phones().unwrap();
        state.remember_phone("AA:BB:CC:DD:EE:01", None).unwrap();
        assert_eq!(
            state.bluetooth_address(Some(other)).unwrap(),
            (real, BluetoothAddressKind::Real)
        );
        std::fs::remove_dir_all(&dir).unwrap();

        // A pseudo-address used for a pair-setup is kept even when the real one appears.
        let dir = temp_dir("lock-pseudo");
        let state = State::open(&dir).unwrap();
        assert_eq!(state.bluetooth_address(None).unwrap().0, pseudo_of(&state));
        state
            .put(ControllerPairing {
                id: b"phone".to_vec(),
                public_key: [9; 32],
                admin: true,
            })
            .unwrap();
        assert_eq!(
            state.bluetooth_address(Some(real)).unwrap(),
            (pseudo_of(&state), BluetoothAddressKind::Pseudo)
        );
        // Forgetting every phone unlocks it again.
        state.forget_phones().unwrap();
        assert_eq!(
            state.bluetooth_address(Some(real)).unwrap(),
            (real, BluetoothAddressKind::Real)
        );
        assert_ne!(pseudo, real);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    fn pseudo_of(state: &State) -> MacAddress {
        pseudo_bluetooth_address(&state.accessory_identity())
    }
}
