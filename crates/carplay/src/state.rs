//! Persistent state: the receiver's pairing identity, paired phones, known iPhones'
//! Bluetooth addresses, the generated Wi-Fi passphrase, and the Wi-Fi networks iPhones
//! named when asked (with their passwords).
//!
//! Everything lives in one TOML file, `state.toml`, in the state directory. It holds a
//! private key, so the directory is created `0700` and the file is written `0600`, atomically
//! (write to a temporary file, then rename).

use std::fmt::Write as _;
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use anyhow::{Context as _, Result, bail};
use carplay_hap::{AccessoryIdentity, ControllerPairing, PairingStore, StoreError};
use rand_core::{OsRng, RngCore};
use serde::{Deserialize, Serialize};
use zeroize::Zeroizing;

/// File name inside the state directory.
pub const STATE_FILE_NAME: &str = "state.toml";

/// The state directory when the receiver runs as root (see `Config::state_dir`).
pub const ROOT_STATE_DIR: &str = "/var/lib/carplay";

/// How many iPhones to remember for reconnecting over Bluetooth.
const MAX_REMEMBERED_PHONES: usize = 8;

/// How many Wi-Fi networks iPhones named to remember.
const MAX_REMEMBERED_NETWORKS: usize = 8;

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct StateFile {
    /// The `pi` UUID; also the pairing identifier in pair-setup and pair-verify.
    pairing_id: String,
    /// Hex Ed25519 seed of the receiver's long-term pairing key.
    accessory_seed: String,
    /// Generated WPA2 passphrase (used unless the configuration sets one).
    wifi_passphrase: String,
    /// Phones that completed pair-setup.
    #[serde(default)]
    controllers: Vec<StoredController>,
    /// iPhones seen over Bluetooth, most recent first.
    #[serde(default)]
    phones: Vec<KnownPhone>,
    /// Bluetooth adapter settings to put back, kept while a pairing window is open.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    bluetooth_restore: Option<AdapterSettings>,
    /// What the receiver changed in firewalld, kept while its firewall hole is open:
    /// firewalld keeps it until it restarts, so a run that is killed leaves it, and the next
    /// start takes it out.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    firewalld_restore: Option<FirewalldRestore>,
    /// Wi-Fi networks iPhones named when asked (WiFiInformation, 0x5701), most recent
    /// first, so later starts of the network need not ask again (iOS asks its user each
    /// time).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    networks: Vec<RememberedNetwork>,
    /// The country this receiver gave its access point from the time zone or as a guess.
    /// The kernel keeps it as its regulatory domain until reboot, so the next start must
    /// not read it back as the kernel's own.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    ap_country: Option<String>,
    /// Five characters (A-Z, 0-9) after "CarPlay" in the default name, so each install's
    /// name is its own; made at the first start (and at the next start of a state from
    /// before there was one).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    name_code: Option<String>,
}

/// A Wi-Fi network an iPhone named, with its password. `Debug` leaves the password out.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RememberedNetwork {
    /// SSID.
    pub ssid: String,
    /// Its password.
    pub passphrase: String,
}

impl std::fmt::Debug for RememberedNetwork {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RememberedNetwork")
            .field("ssid", &self.ssid)
            .field("passphrase", &"<redacted>")
            .finish()
    }
}

/// The Wi-Fi networks iPhones named, most recent first, from the state in `dir`, without
/// creating it; empty if there is none or it cannot be read.
pub fn remembered_networks(dir: &Path) -> Vec<RememberedNetwork> {
    let Ok(text) = std::fs::read_to_string(dir.join(STATE_FILE_NAME)).map(Zeroizing::new) else {
        return Vec::new();
    };
    toml::from_str::<StateFile>(&text)
        .map(|file| file.networks)
        .unwrap_or_default()
}

/// Carries the pairings made while the receiver ran as root over to a normal user's state
/// directory `dir`, so iPhones need not pair again: when `dir` holds no paired iPhone and
/// `earlier` (the root state directory) holds some and can be read, which `carplay setup`
/// allows the `carplay` group. Copies the state and the settings saved on the screen (both
/// mode 600), keeping what a killed run in `dir` left to put back; `earlier` stays as it
/// is. Returns how many paired iPhones came over.
///
/// # Errors
///
/// When `dir` would take them but `earlier`'s state may not be read (permission denied:
/// for example from a login that started before setup added the user to the group), and
/// when writing fails.
pub fn carry_over(earlier: &Path, dir: &Path) -> Result<usize> {
    if earlier == dir {
        return Ok(0);
    }
    let read = |dir: &Path| -> std::io::Result<Option<StateFile>> {
        let text = std::fs::read_to_string(dir.join(STATE_FILE_NAME)).map(Zeroizing::new)?;
        Ok(toml::from_str(&text).ok())
    };
    let path = dir.join(STATE_FILE_NAME);
    let own = if path.exists() {
        match read(dir).ok().flatten() {
            Some(file) if paired(&file) == 0 => Some(file),
            // Its own pairings, or a file that cannot be read: left alone.
            _ => return Ok(0),
        }
    } else {
        None
    };
    let mut earlier_file = match read(earlier) {
        Ok(Some(file)) if paired(&file) > 0 => file,
        Err(err) if err.kind() == std::io::ErrorKind::PermissionDenied => {
            return Err(err)
                .with_context(|| format!("reading {}", earlier.join(STATE_FILE_NAME).display()));
        }
        // None there, nothing paired, or not a state.
        _ => return Ok(0),
    };
    // What a run here that was killed left changed in firewalld and on the Bluetooth
    // adapter, for the next start to put back, and the country it gave the kernel: kept, as
    // they describe this computer now (root's own state keeps what root's runs left).
    if let Some(own) = own {
        earlier_file.bluetooth_restore = own.bluetooth_restore.or(earlier_file.bluetooth_restore);
        earlier_file.firewalld_restore = own.firewalld_restore.or(earlier_file.firewalld_restore);
        earlier_file.ap_country = own.ap_country.or(earlier_file.ap_country);
    }
    create_private_dir(dir)?;
    write_private(&path, &earlier_file)?;
    let settings = dir.join(crate::settings::SETTINGS_FILE_NAME);
    if !settings.exists()
        && let Ok(text) = std::fs::read(earlier.join(crate::settings::SETTINGS_FILE_NAME))
    {
        let mut options = std::fs::OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
        options
            .open(&settings)
            .and_then(|mut out| out.write_all(&text))
            .with_context(|| format!("writing {}", settings.display()))?;
    }
    Ok(paired(&earlier_file))
}

/// How many paired iPhones [`carry_over`] would take from the state in `dir`; 0 if there
/// is none or it cannot be read.
pub fn pairings_to_carry(dir: &Path) -> usize {
    std::fs::read_to_string(dir.join(STATE_FILE_NAME))
        .ok()
        .map(Zeroizing::new)
        .and_then(|text| toml::from_str::<StateFile>(&text).ok())
        .map_or(0, |file| paired(&file))
}

/// The paired iPhones in a state, as [`carry_over`] counts them: the larger of the
/// pair-setup pairings and the iPhones known over Bluetooth.
fn paired(file: &StateFile) -> usize {
    file.controllers.len().max(file.phones.len())
}

/// This install's name code from the state in `dir`, without creating it: five characters
/// A-Z and 0-9, made at the first start, that follow "CarPlay" in the default name.
pub fn name_code(dir: &Path) -> Option<String> {
    let text = std::fs::read_to_string(dir.join(STATE_FILE_NAME))
        .map(Zeroizing::new)
        .ok()?;
    toml::from_str::<StateFile>(&text)
        .ok()?
        .name_code
        .filter(|code| is_name_code(code))
}

/// How many iPhones completed pair-setup, from the state in `dir`, without creating or
/// changing anything (as [`State::open`] may: it makes the directory private and gives an
/// older state its name code); `None` if there is no state yet.
///
/// # Errors
///
/// If the state cannot be read, or is not a valid state.
pub fn paired_count(dir: &Path) -> Result<Option<usize>> {
    let path = dir.join(STATE_FILE_NAME);
    let text = match std::fs::read_to_string(&path) {
        Ok(text) => Zeroizing::new(text),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(err) => return Err(err).with_context(|| format!("reading {}", path.display())),
    };
    let file: StateFile =
        toml::from_str(&text).with_context(|| format!("parsing {}", path.display()))?;
    parse_seed(&file.accessory_seed)
        .with_context(|| format!("{}: accessory_seed", path.display()))?;
    Ok(Some(file.controllers.len()))
}

/// Whether `text` is a Bluetooth address as [`KnownPhone`] keeps it, `AA:BB:CC:DD:EE:FF`.
fn is_address(text: &str) -> bool {
    text.len() == 17
        && text.split(':').count() == 6
        && text
            .split(':')
            .all(|part| part.len() == 2 && part.bytes().all(|b| b.is_ascii_hexdigit()))
}

/// Five characters, each A-Z or 0-9.
fn is_name_code(code: &str) -> bool {
    code.len() == 5
        && code
            .bytes()
            .all(|b| b.is_ascii_uppercase() || b.is_ascii_digit())
}

/// The country this receiver last gave its access point from the time zone or as a guess,
/// from the state in `dir`, without creating it.
pub fn self_set_country(dir: &Path) -> Option<String> {
    let text = std::fs::read_to_string(dir.join(STATE_FILE_NAME))
        .map(Zeroizing::new)
        .ok()?;
    toml::from_str::<StateFile>(&text).ok()?.ap_country
}

/// Bluetooth adapter settings that a pairing window changed, with the values to put back.
/// Absent fields were not changed.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AdapterSettings {
    /// Adapter name, e.g. `hci0`.
    pub adapter: String,
    /// Alias; empty means none (the system name).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub alias: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pairable: Option<bool>,
    /// Seconds; 0 means no timeout.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pairable_timeout: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub discoverable: Option<bool>,
    /// Seconds; 0 means no timeout.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub discoverable_timeout: Option<u32>,
    /// Class of Device, the raw 24-bit value.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub class: Option<u32>,
    /// Adapter address, `AA:BB:CC:DD:EE:FF`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub address: Option<String>,
    /// The alias the pairing window set.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub window_alias: Option<String>,
    /// The timeout the pairing window set, in seconds.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub window_timeout: Option<u32>,
}

/// What the receiver changed in firewalld's run-time configuration and has not undone yet
/// (`carplay_net::firewall::FirewalldChanges`). Absent fields were not changed.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FirewalldRestore {
    /// The interface moved into the `trusted` zone.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub trusted_interface: Option<String>,
    /// The zone it was in before; absent for none.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub previous_zone: Option<String>,
    /// The zone `port` was opened in.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub port_zone: Option<String>,
    /// The TCP port opened.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub port: Option<u16>,
    /// Addresses (phones) added to the `trusted` zone.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub trusted_sources: Vec<std::net::IpAddr>,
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
            let mut file: StateFile =
                toml::from_str(&text).with_context(|| format!("parsing {}", path.display()))?;
            parse_seed(&file.accessory_seed)
                .with_context(|| format!("{}: accessory_seed", path.display()))?;
            if !file.name_code.as_deref().is_some_and(is_name_code) {
                let code = random_name_code();
                tracing::info!(code, "gave this receiver its own name code");
                file.name_code = Some(code);
                write_private(&path, &file)?;
            }
            file
        } else {
            let file = StateFile::generate();
            write_private(&path, &file)?;
            tracing::info!(path = %path.display(), "created a new receiver identity");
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

    /// Path of the state file.
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// The receiver's long-term pairing identity.
    pub fn accessory_identity(&self) -> AccessoryIdentity {
        let file = self.lock();
        // Validated in `open`.
        let seed = parse_seed(&file.accessory_seed).unwrap_or_default();
        AccessoryIdentity::new(file.pairing_id.clone(), *seed)
    }

    /// This install's name code (A-Z, 0-9; see [`name_code`]).
    pub fn name_code(&self) -> String {
        // Set in `open`.
        self.lock().name_code.clone().unwrap_or_default()
    }

    /// The generated Wi-Fi passphrase.
    pub fn wifi_passphrase(&self) -> String {
        self.lock().wifi_passphrase.clone()
    }

    /// iPhones seen over Bluetooth, most recent first.
    pub fn known_phones(&self) -> Vec<KnownPhone> {
        self.lock().phones.clone()
    }

    /// Records an iPhone as the most recently seen one. Its address comes from the phone, so
    /// one that is not an address is refused: it would take a known iPhone's place.
    pub fn remember_phone(&self, bluetooth_address: &str, name: Option<&str>) -> Result<()> {
        let address = bluetooth_address.to_ascii_uppercase();
        if !is_address(&address) {
            let shown: String = bluetooth_address.chars().take(40).collect();
            bail!("not remembering the iPhone: {shown:?} is not a Bluetooth address");
        }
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

    /// Bluetooth adapter settings left by a pairing window that was still open when the
    /// receiver last stopped.
    pub fn bluetooth_restore(&self) -> Option<AdapterSettings> {
        self.lock().bluetooth_restore.clone()
    }

    /// Records the settings to put back while a pairing window is open (`None` once it
    /// has closed). Writes the file only if the value changes.
    pub fn set_bluetooth_restore(&self, settings: Option<AdapterSettings>) -> Result<()> {
        if self.lock().bluetooth_restore == settings {
            return Ok(());
        }
        self.update(|file| file.bluetooth_restore = settings)
    }

    /// What a run left changed in firewalld (it was killed with its firewall hole open).
    pub fn firewalld_restore(&self) -> Option<FirewalldRestore> {
        self.lock().firewalld_restore.clone()
    }

    /// Records what the firewall hole has changed in firewalld (`None` once it is undone).
    /// Writes the file only if the value changes.
    pub fn set_firewalld_restore(&self, restore: Option<FirewalldRestore>) -> Result<()> {
        if self.lock().firewalld_restore == restore {
            return Ok(());
        }
        self.update(|file| file.firewalld_restore = restore)
    }

    /// Number of phones that completed pair-setup.
    pub fn paired_count(&self) -> usize {
        self.lock().controllers.len()
    }

    /// Remembers the network an iPhone named, first in the list; one entry per SSID.
    /// Writes the file only if something changes.
    pub fn remember_network(&self, ssid: &str, passphrase: &str) -> Result<()> {
        let network = RememberedNetwork {
            ssid: ssid.to_owned(),
            passphrase: passphrase.to_owned(),
        };
        if self.lock().networks.first() == Some(&network) {
            return Ok(());
        }
        self.update(|file| {
            file.networks.retain(|n| n.ssid != ssid);
            file.networks.insert(0, network);
            file.networks.truncate(MAX_REMEMBERED_NETWORKS);
        })
    }

    /// Records the country the access point was started with when the receiver chose it
    /// itself (the time zone or a guess), `None` when it came from the configuration or
    /// the kernel. Writes the file only if something changes.
    pub fn set_ap_country(&self, country: Option<&str>) -> Result<()> {
        if self.lock().ap_country.as_deref() == country {
            return Ok(());
        }
        self.update(|file| file.ap_country = country.map(str::to_owned))
    }

    /// Forgets the network named `ssid`; returns whether it was remembered.
    pub fn forget_network(&self, ssid: &str) -> Result<bool> {
        if !self.lock().networks.iter().any(|n| n.ssid == ssid) {
            return Ok(false);
        }
        self.update(|file| file.networks.retain(|n| n.ssid != ssid))?;
        Ok(true)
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
            wifi_passphrase: random_passphrase(),
            controllers: Vec::new(),
            phones: Vec::new(),
            bluetooth_restore: None,
            firewalld_restore: None,
            networks: Vec::new(),
            ap_country: None,
            name_code: Some(random_name_code()),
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

/// A name code: five characters, each uniformly A-Z or 0-9.
fn random_name_code() -> String {
    const ALPHABET: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZ0123456789";
    // 252 = 7 x 36: bytes from 252 up are drawn again, so each character is uniform.
    let limit = 252;
    let mut out = String::with_capacity(5);
    while out.len() < 5 {
        let mut byte = [0u8; 1];
        OsRng.fill_bytes(&mut byte);
        if byte[0] < limit {
            out.push(char::from(ALPHABET[usize::from(byte[0]) % ALPHABET.len()]));
        }
    }
    out
}

/// A 16-character passphrase from an alphabet without look-alike characters (about 90 bits).
fn random_passphrase() -> String {
    const ALPHABET: &[u8] = b"abcdefghijkmnpqrstuvwxyzACDEFGHJKLMNPQRTUVWXY346789";
    let limit = u8::MAX - (u8::MAX % u8::try_from(ALPHABET.len()).unwrap_or(1));
    let mut out = String::with_capacity(16);
    while out.len() < 16 {
        let mut byte = [0u8; 1];
        OsRng.fill_bytes(&mut byte);
        // Rejection sampling keeps the choice uniform.
        if byte[0] < limit {
            out.push(char::from(ALPHABET[usize::from(byte[0]) % ALPHABET.len()]));
        }
    }
    out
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

/// Creates `dir` (and its parents) owner-only. An existing directory that others can reach
/// is made owner-only only when it holds the receiver's state ([`STATE_FILE_NAME`]), which
/// makes it the receiver's own; any other is refused, since `state_dir` may name a
/// directory that is not the receiver's to change.
#[cfg(unix)]
pub fn create_private_dir(dir: &Path) -> Result<()> {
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
        if !std::fs::symlink_metadata(dir.join(STATE_FILE_NAME)).is_ok_and(|meta| meta.is_file()) {
            bail!(
                "{} is open to other users (mode {:o}) and holds no CarPlay state, so CarPlay \
                 does not change its mode; it keeps a private key in its state directory. Set \
                 state_dir to a directory of its own that does not exist yet (CarPlay creates \
                 it private), or, if this one is only for CarPlay, run `chmod 700 {}`",
                dir.display(),
                mode & 0o7777,
                crate::privilege::shell_word(dir)
            );
        }
        std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700))
            .with_context(|| format!("restricting {}", dir.display()))?;
    }
    Ok(())
}

#[cfg(not(unix))]
pub fn create_private_dir(dir: &Path) -> Result<()> {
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
mod tests {
    use super::*;

    fn temp_dir(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("carplay-state-{name}-{}", random_uuid()));
        let _ = std::fs::remove_dir_all(&dir);
        dir
    }

    #[test]
    fn identity_persists_across_opens() {
        let dir = temp_dir("persist");
        let first = State::open(&dir).unwrap();
        let identity = first.accessory_identity();
        let passphrase = first.wifi_passphrase();
        assert_eq!(passphrase.len(), 16);
        drop(first);
        let second = State::open(&dir).unwrap();
        assert_eq!(second.accessory_identity().seed(), identity.seed());
        assert_eq!(
            second.accessory_identity().pairing_id(),
            identity.pairing_id()
        );
        assert_eq!(second.wifi_passphrase(), passphrase);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            let mode = std::fs::metadata(second.path())
                .unwrap()
                .permissions()
                .mode();
            assert_eq!(mode & 0o777, 0o600);
            let mode = std::fs::metadata(&dir).unwrap().permissions().mode();
            assert_eq!(mode & 0o777, 0o700);
        }
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn networks_iphones_named_are_remembered_privately() {
        let dir = temp_dir("networks");
        assert_eq!(remembered_networks(&dir), []);
        let state = State::open(&dir).unwrap();
        let text = std::fs::read_to_string(state.path()).unwrap();
        assert!(!text.contains("networks"), "absent until used: {text}");
        state.remember_network("Home", "correct horse").unwrap();
        state.remember_network("Office", "battery staple").unwrap();
        state.remember_network("Home", "new password").unwrap();
        let names: Vec<(String, String)> = remembered_networks(&dir)
            .into_iter()
            .map(|n| (n.ssid, n.passphrase))
            .collect();
        assert_eq!(
            names,
            [
                ("Home".to_owned(), "new password".to_owned()),
                ("Office".to_owned(), "battery staple".to_owned())
            ],
            "most recent first, one per SSID"
        );
        assert!(!format!("{:?}", remembered_networks(&dir)).contains("new password"));
        assert!(state.forget_network("Office").unwrap());
        assert!(!state.forget_network("Office").unwrap());
        // The country the receiver set itself, until it no longer chooses one.
        assert_eq!(self_set_country(&dir), None);
        state.set_ap_country(Some("DE")).unwrap();
        assert_eq!(self_set_country(&dir).as_deref(), Some("DE"));
        state.set_ap_country(None).unwrap();
        assert_eq!(self_set_country(&dir), None);
        drop(state);
        let again = State::open(&dir).unwrap();
        assert_eq!(remembered_networks(&dir).len(), 1);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            let mode = std::fs::metadata(again.path())
                .unwrap()
                .permissions()
                .mode();
            assert_eq!(mode & 0o777, 0o600);
        }
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn each_install_gets_its_own_name_code_once() {
        let dir = temp_dir("name-code");
        assert_eq!(name_code(&dir), None);
        let state = State::open(&dir).unwrap();
        let code = state.name_code();
        assert!(is_name_code(&code), "{code}");
        assert_eq!(name_code(&dir), Some(code.clone()));
        drop(state);
        assert_eq!(State::open(&dir).unwrap().name_code(), code, "kept");
        // A state from before name codes gets one at its next start.
        let path = dir.join(STATE_FILE_NAME);
        let text = std::fs::read_to_string(&path).unwrap();
        let old: Vec<&str> = text
            .lines()
            .filter(|l| !l.starts_with("name_code"))
            .collect();
        let old = old.join("\n");
        std::fs::write(&path, old).unwrap();
        assert_eq!(name_code(&dir), None);
        let added = State::open(&dir).unwrap().name_code();
        assert!(is_name_code(&added), "{added}");
        assert_eq!(name_code(&dir), Some(added));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn name_codes_are_five_of_a_z_and_0_9() {
        let mut seen = std::collections::BTreeSet::new();
        for _ in 0..2000 {
            let code = random_name_code();
            assert!(is_name_code(&code), "{code}");
            seen.extend(code.chars());
        }
        // 10,000 draws reach all 36 characters.
        assert_eq!(seen.len(), 36);
        for bad in ["", "ABCD", "ABCDEF", "abcde", "AB-DE", "ÄBCDE"] {
            assert!(!is_name_code(bad), "{bad}");
        }
    }

    #[test]
    fn pairings_made_as_root_carry_over_to_a_user_with_none() {
        let root = temp_dir("carry-root");
        let user = temp_dir("carry-user");
        // Nothing paired as root: nothing to carry.
        assert_eq!(pairings_to_carry(&root), 0, "no state");
        drop(State::open(&root).unwrap());
        assert_eq!(pairings_to_carry(&root), 0, "a state with nothing paired");
        assert_eq!(carry_over(&root, &user).unwrap(), 0);
        assert!(!user.join(STATE_FILE_NAME).exists());

        let earlier = State::open(&root).unwrap();
        earlier
            .remember_phone("AA:BB:CC:DD:EE:01", Some("Anna's iPhone"))
            .unwrap();
        assert_eq!(pairings_to_carry(&root), 1);
        let identity = earlier.accessory_identity();
        std::fs::write(
            root.join(crate::settings::SETTINGS_FILE_NAME),
            "name = \"Van\"\n",
        )
        .unwrap();
        // A user state with nothing paired (an earlier start) is replaced.
        drop(State::open(&user).unwrap());
        assert_eq!(carry_over(&root, &user).unwrap(), 1);
        let carried = State::open(&user).unwrap();
        assert_eq!(carried.known_phones().len(), 1);
        assert_eq!(
            carried.accessory_identity().pairing_id(),
            identity.pairing_id(),
            "the same receiver to the iPhones"
        );
        assert_eq!(
            std::fs::read_to_string(user.join(crate::settings::SETTINGS_FILE_NAME)).unwrap(),
            "name = \"Van\"\n"
        );
        #[cfg(unix)]
        for file in [STATE_FILE_NAME, crate::settings::SETTINGS_FILE_NAME] {
            use std::os::unix::fs::PermissionsExt as _;
            let mode = std::fs::metadata(user.join(file))
                .unwrap()
                .permissions()
                .mode();
            assert_eq!(mode & 0o777, 0o600, "{file}");
        }
        // Once the user has pairings of its own, they stay.
        earlier
            .remember_phone("AA:BB:CC:DD:EE:02", Some("Work iPhone"))
            .unwrap();
        assert_eq!(carry_over(&root, &user).unwrap(), 0);
        assert_eq!(State::open(&user).unwrap().known_phones().len(), 1);
        assert_eq!(carry_over(&root, &root).unwrap(), 0);
        std::fs::remove_dir_all(&root).unwrap();
        std::fs::remove_dir_all(&user).unwrap();
    }

    /// The user's receiver ran with nothing paired (root's pairings could not be read
    /// then) and was killed with its firewall hole and a pairing window open: once root's
    /// pairings carry over, the next start still puts those back.
    #[test]
    fn what_a_killed_run_left_to_put_back_is_kept_when_pairings_carry_over() {
        let root = temp_dir("carry-restore-root");
        let user = temp_dir("carry-restore-user");
        State::open(&root)
            .unwrap()
            .remember_phone("AA:BB:CC:DD:EE:01", None)
            .unwrap();
        let own = State::open(&user).unwrap();
        let firewalld = FirewalldRestore {
            trusted_interface: Some("wlan0".to_owned()),
            previous_zone: Some("public".to_owned()),
            ..FirewalldRestore::default()
        };
        let bluetooth = AdapterSettings {
            adapter: "hci0".to_owned(),
            pairable: Some(false),
            ..AdapterSettings::default()
        };
        own.set_firewalld_restore(Some(firewalld.clone())).unwrap();
        own.set_bluetooth_restore(Some(bluetooth.clone())).unwrap();
        own.set_ap_country(Some("DE")).unwrap();
        drop(own);
        assert_eq!(carry_over(&root, &user).unwrap(), 1);
        let carried = State::open(&user).unwrap();
        assert_eq!(carried.known_phones().len(), 1, "root's pairings");
        assert_eq!(carried.firewalld_restore(), Some(firewalld));
        assert_eq!(carried.bluetooth_restore(), Some(bluetooth));
        assert_eq!(self_set_country(&user).as_deref(), Some("DE"));
        // Root's state is as it was.
        assert_eq!(State::open(&root).unwrap().firewalld_restore(), None);
        std::fs::remove_dir_all(&root).unwrap();
        std::fs::remove_dir_all(&user).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn root_pairings_that_cannot_be_read_are_an_error_only_when_they_would_carry_over() {
        use std::os::unix::fs::PermissionsExt as _;
        // Root reads them anyway.
        if crate::config::is_root() {
            return;
        }
        let root = temp_dir("carry-denied-root");
        let user = temp_dir("carry-denied-user");
        State::open(&root)
            .unwrap()
            .remember_phone("AA:BB:CC:DD:EE:01", None)
            .unwrap();
        // As root's state is for a login without the `carplay` group.
        std::fs::set_permissions(&root, std::fs::Permissions::from_mode(0o000)).unwrap();
        let err = carry_over(&root, &user).unwrap_err();
        assert!(
            err.chain().any(|cause| cause
                .downcast_ref::<std::io::Error>()
                .is_some_and(|io| io.kind() == std::io::ErrorKind::PermissionDenied)),
            "{err:#}"
        );
        assert!(!user.join(STATE_FILE_NAME).exists());
        // With pairings of its own, the user's receiver does not look.
        State::open(&user)
            .unwrap()
            .remember_phone("AA:BB:CC:DD:EE:02", None)
            .unwrap();
        assert_eq!(carry_over(&root, &user).unwrap(), 0);
        std::fs::set_permissions(&root, std::fs::Permissions::from_mode(0o700)).unwrap();
        std::fs::remove_dir_all(&root).unwrap();
        std::fs::remove_dir_all(&user).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn an_existing_open_directory_is_made_private_only_when_it_holds_the_state() {
        use std::os::unix::fs::PermissionsExt as _;
        let mode = |dir: &Path| std::fs::metadata(dir).unwrap().permissions().mode() & 0o777;
        let set_mode = |dir: &Path, mode: u32| {
            std::fs::set_permissions(dir, std::fs::Permissions::from_mode(mode)).unwrap();
        };
        // A directory of someone's own, named as state_dir: refused, its mode kept.
        let dir = temp_dir("open-dir");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("notes.txt"), "mine").unwrap();
        set_mode(&dir, 0o755);
        let err = format!("{:#}", State::open(&dir).unwrap_err());
        assert!(
            err.contains("(mode 755)") && err.contains("chmod 700"),
            "{err}"
        );
        assert_eq!(mode(&dir), 0o755);
        assert!(!dir.join(STATE_FILE_NAME).exists());
        assert!(carry_over(&temp_dir("open-dir-none"), &dir).is_ok());
        // Owner-only already: used as it is.
        set_mode(&dir, 0o700);
        drop(State::open(&dir).unwrap());
        // The receiver's own, holding its state, opened up since: private again.
        set_mode(&dir, 0o750);
        drop(State::open(&dir).unwrap());
        assert_eq!(mode(&dir), 0o700);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn pairings_round_trip() {
        let dir = temp_dir("pairings");
        let state = State::open(&dir).unwrap();
        let pairing = ControllerPairing {
            id: b"8E2F6B1C-4D3A-4F5E-9B7C-1A2D3E4F5A6B".to_vec(),
            public_key: [9; 32],
            admin: true,
        };
        state.put(pairing.clone()).unwrap();
        state.put(pairing.clone()).unwrap();
        assert_eq!(state.list(), vec![pairing.clone()]);
        drop(state);
        let state = State::open(&dir).unwrap();
        assert_eq!(state.get(&pairing.id), Some(pairing.clone()));
        state.remove(&pairing.id).unwrap();
        assert_eq!(state.get(&pairing.id), None);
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
        assert_eq!(phones[0].name.as_deref(), Some("Phone"));
        assert_eq!(phones[1].bluetooth_address, "AA:BB:CC:DD:EE:09");
        // The address comes from the phone: anything else is refused, not remembered in a
        // known iPhone's place.
        for bad in [
            "",
            "AA:BB:CC:DD:EE",
            "AA:BB:CC:DD:EE:0G",
            "AABBCCDDEEFF00000",
            "x",
        ] {
            assert!(state.remember_phone(bad, Some("Phone")).is_err(), "{bad}");
        }
        assert_eq!(state.known_phones(), phones);
        state.forget_phones().unwrap();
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
    fn bluetooth_restore_survives_a_restart_and_clears() {
        let dir = temp_dir("bt-restore");
        let state = State::open(&dir).unwrap();
        assert_eq!(state.bluetooth_restore(), None);
        let settings = AdapterSettings {
            adapter: "hci0".to_owned(),
            alias: Some(String::new()),
            pairable: Some(false),
            pairable_timeout: Some(0),
            discoverable: None,
            discoverable_timeout: None,
            class: Some(0x7c_0104),
            address: Some("9C:12:21:D7:25:81".to_owned()),
            window_alias: Some("CarPlay".to_owned()),
            window_timeout: Some(180),
        };
        state.set_bluetooth_restore(Some(settings.clone())).unwrap();
        drop(state);
        let state = State::open(&dir).unwrap();
        assert_eq!(state.bluetooth_restore(), Some(settings));
        state.set_bluetooth_restore(None).unwrap();
        drop(state);
        let text = std::fs::read_to_string(dir.join(STATE_FILE_NAME)).unwrap();
        assert!(!text.contains("bluetooth_restore"), "{text}");
        assert_eq!(State::open(&dir).unwrap().bluetooth_restore(), None);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn firewalld_restore_survives_a_restart_and_clears() {
        let dir = temp_dir("firewalld-restore");
        let state = State::open(&dir).unwrap();
        assert_eq!(state.firewalld_restore(), None);
        let own = FirewalldRestore {
            trusted_interface: Some("carplay0".to_owned()),
            ..FirewalldRestore::default()
        };
        state.set_firewalld_restore(Some(own.clone())).unwrap();
        drop(state);
        let state = State::open(&dir).unwrap();
        assert_eq!(state.firewalld_restore(), Some(own));
        let shared = FirewalldRestore {
            port_zone: Some("public".to_owned()),
            port: Some(7000),
            trusted_sources: vec![
                "192.168.1.50".parse().unwrap(),
                "fe80::1c2:3ff:fe04:506".parse().unwrap(),
            ],
            ..FirewalldRestore::default()
        };
        state.set_firewalld_restore(Some(shared.clone())).unwrap();
        drop(state);
        let text = std::fs::read_to_string(dir.join(STATE_FILE_NAME)).unwrap();
        assert!(
            text.contains(
                "[firewalld_restore]\nport_zone = \"public\"\nport = 7000\n\
                 trusted_sources = [\n    \"192.168.1.50\",\n    \"fe80::1c2:3ff:fe04:506\",\n]\n"
            ),
            "{text}"
        );
        let state = State::open(&dir).unwrap();
        assert_eq!(state.firewalld_restore(), Some(shared));
        state.set_firewalld_restore(None).unwrap();
        drop(state);
        let text = std::fs::read_to_string(dir.join(STATE_FILE_NAME)).unwrap();
        assert!(!text.contains("firewalld"), "{text}");
        assert_eq!(State::open(&dir).unwrap().firewalld_restore(), None);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn uuid_and_passphrase_shapes() {
        let uuid = random_uuid();
        assert_eq!(uuid.len(), 36);
        assert_eq!(&uuid[14..15], "4");
        let passphrase = random_passphrase();
        assert!(passphrase.chars().all(|c| c.is_ascii_alphanumeric()));
        assert!(!passphrase.contains(['0', 'O', 'o', 'l', '1', 'I']));
    }
}
