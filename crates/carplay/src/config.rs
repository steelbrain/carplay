//! The configuration file. Every setting has a default, so running with no file works.

use std::net::Ipv4Addr;
use std::path::{Path, PathBuf};

use anyhow::{Context as _, Result, bail};
use carplay_airplay::info::{OemApp, OemIcon};
use serde::{Deserialize, Serialize};

/// Where the configuration file is looked for when `--config` is not given.
pub const DEFAULT_CONFIG_PATHS: &[&str] = &["carplay.toml", "/etc/carplay/carplay.toml"];

/// The whole configuration.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Config {
    /// Name shown on the iPhone, as the Bluetooth alias, the Wi-Fi SSID prefix and the
    /// AirPlay name. Without it, `CarPlay-` and this install's name code ([`Config::name`]).
    pub name: Option<String>,
    /// The default name with this install's code, `CarPlay-XXXXX` (see
    /// [`Config::set_name_code`]).
    #[serde(skip)]
    pub default_name: Option<String>,
    /// Directory holding `certificate.p7b` and `identity.pk8`, used instead of the
    /// identity embedded at build time (for developers).
    pub identity_dir: Option<PathBuf>,
    /// Directory for pairing state (keys, paired phones, the Wi-Fi passphrase).
    pub state_dir: Option<PathBuf>,
    /// Wi-Fi access point.
    pub wifi: WifiConfig,
    /// Bluetooth.
    pub bluetooth: BluetoothConfig,
    /// Screen.
    pub display: DisplayConfig,
    /// Audio.
    pub audio: AudioConfig,
    /// `[vehicle]` from older files: read so they still load, then ignored with a warning
    /// ([`Config::retired_keys`]). The phone is told manufacturer `carplay-rs`, model
    /// `Linux`.
    #[serde(rename = "vehicle")]
    pub retired_vehicle: Option<toml::Value>,
    /// The receiver's own app in the CarPlay dock.
    pub host_app: HostAppConfig,
    /// The language of the home screen: only from `settings.toml`, where the screen's
    /// Language setting saves it (`crate::settings`).
    #[serde(skip)]
    pub language: carplay_ui::LanguageSetting,
}

/// Which network the iPhone uses, and how the receiver's own relates to the host's Wi-Fi
/// connection. `Auto` is the normal case; the others are for developers and unusual
/// hardware, and never fall back (see `network::decide`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum WifiMode {
    /// The receiver's own network: if the interface is connected to a network, beside it
    /// on a virtual interface (same channel), so the host stays online; otherwise on the
    /// interface itself. If this computer cannot run it, the network the host is on, when
    /// that works without settings (as with `Shared`).
    #[default]
    Auto,
    /// Use the interface itself. A connection the host has on it is dropped while the
    /// receiver runs.
    Dedicated,
    /// Always run on a virtual interface beside the interface.
    Virtual,
    /// No network of the receiver's own: the iPhone uses the network the host is on (Wi-Fi
    /// or Ethernet), which must be WPA2 Personal with a password and let its clients reach
    /// each other. See [`SharedConfig`].
    Shared,
}

/// The program that runs the access point.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WifiBackend {
    /// hostapd if installed, else wpa_supplicant.
    #[default]
    Auto,
    /// hostapd.
    Hostapd,
    /// wpa_supplicant's access point mode (installed with nearly every Wi-Fi setup).
    WpaSupplicant,
}

/// Name of the virtual interface the access point runs on beside the host's connection.
/// The udev rule `carplay setup` installs keeps NetworkManager off `carplay*` interfaces,
/// so the name is fixed.
pub const VIRTUAL_INTERFACE: &str = "carplay0";

/// `[wifi]`.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct WifiConfig {
    /// Wireless interface to use. Default: a Wi-Fi interface that is not connected to a
    /// network, else the first one. With `mode = "shared"`, any interface (Wi-Fi or
    /// Ethernet); default: the one carrying the default route.
    pub interface: Option<String>,
    /// Whether to run beside the host's Wi-Fi connection, take the interface over, or use
    /// the host's network itself.
    pub mode: WifiMode,
    /// `virtual_interface` from older files: read so they still load, then ignored with a
    /// warning ([`Config::retired_keys`]); the name is always [`VIRTUAL_INTERFACE`].
    #[serde(rename = "virtual_interface")]
    pub retired_virtual_interface: Option<toml::Value>,
    /// The program that runs the access point.
    pub backend: WifiBackend,
    /// SSID. Default: `<name>-<last 4 hex digits of the interface MAC>`.
    pub ssid: Option<String>,
    /// WPA2 passphrase (8 to 63 printable ASCII characters). Default: generated once and
    /// kept in the state directory.
    pub passphrase: Option<String>,
    /// Channel, for developers. Default: the first channel the radio can start an access
    /// point on under its regulatory rules: 36, then the other 5 GHz channels without
    /// radar detection (149 first), then 2.4 GHz 6, 1 or 11 (CarPlay wants 5 GHz on
    /// iPhones that support it). Beside a connected interface the network's channel is
    /// used instead.
    pub channel: Option<u8>,
    /// Use 2.4 GHz (channel 6 unless `channel` is set), for developers. The receiver
    /// already picks 2.4 GHz on hardware that cannot start a 5 GHz access point.
    pub band_2ghz: bool,
    /// Regulatory country code for the access point, e.g. `US` or `DE`, for developers.
    /// Default: the kernel's regulatory domain when it names a country, else the country
    /// of the system time zone, else `US` as a guess (logged, and `carplay check` says
    /// so).
    pub country: Option<String>,
    /// Address of the access point; DHCP hands out the rest of the /24.
    /// Default: `10.122.81.1` (a range home networks rarely use).
    pub address: Option<Ipv4Addr>,
    /// The host's network that the iPhone uses with `mode = "shared"`, or as `"auto"`'s
    /// fallback.
    pub shared: SharedConfig,
}

/// `[wifi.shared]`: the network the iPhone is sent to with `wifi.mode = "shared"`, or
/// when `"auto"` falls back to the host's network.
#[derive(Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct SharedConfig {
    /// The network's name (SSID). Default: the Wi-Fi network the host is connected to; on
    /// Ethernet, the one an iPhone named before, else the iPhone is asked (Bluetooth). Set
    /// it when the iPhone uses another name of the same network (a router whose bands have
    /// different names).
    pub ssid: Option<String>,
    /// The network's password. Default: read from NetworkManager (as root, for a
    /// connection whose password is stored system-wide), else the one an iPhone named
    /// before, else the iPhone is asked over Bluetooth (iOS asks its user to allow it).
    pub passphrase: Option<String>,
    /// Also advertise the receiver with Bonjour (`_airplay._tcp`) on the network, and look
    /// for iPhones there. Off by default: every Apple device on the network would see it,
    /// and the iPhone learns the address over Bluetooth anyway.
    pub bonjour: bool,
}

impl std::fmt::Debug for SharedConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SharedConfig")
            .field("ssid", &self.ssid)
            .field(
                "passphrase",
                &self.passphrase.as_ref().map(|_| "<redacted>"),
            )
            .field("bonjour", &self.bonjour)
            .finish()
    }
}

/// `[bluetooth]`.
#[derive(Debug, Clone, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct BluetoothConfig {
    /// Use Bluetooth for discovery and the wireless handoff. Without it the iPhone can only
    /// connect if it already knows this receiver's Wi-Fi network.
    pub enabled: bool,
    /// Adapter name, e.g. `hci0`. Default: BlueZ's default adapter.
    pub adapter: Option<String>,
    /// `discoverable` from older files: read so they still load, then ignored with a
    /// warning ([`Config::retired_keys`]). iPhones find the receiver over Bluetooth only
    /// during a pairing window.
    #[serde(rename = "discoverable")]
    pub retired_discoverable: Option<toml::Value>,
}

impl Default for BluetoothConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            adapter: None,
            retired_discoverable: None,
        }
    }
}

/// `[display]`.
#[derive(Debug, Clone, Deserialize)]
#[serde(default, deny_unknown_fields)]
#[allow(clippy::struct_excessive_bools)] // Mirrors independent on/off settings in the file.
pub struct DisplayConfig {
    /// Show the UI. With `false` the receiver runs headless (video is dropped).
    pub enabled: bool,
    /// Video width in pixels.
    pub width: u16,
    /// Video height in pixels.
    pub height: u16,
    /// Physical width in millimetres; with `height_mm` it sets the UI's aspect and scale.
    /// Default: derived from the pixel size at 160 dpi.
    pub width_mm: Option<u16>,
    /// Physical height in millimetres.
    pub height_mm: Option<u16>,
    /// Frame rate to ask for: 30 or 60.
    pub fps: u8,
    /// Start fullscreen.
    pub fullscreen: bool,
    /// Night mode: CarPlay's dark map appearance when `true`. The receiver's own screen is
    /// dark unless this is `false`.
    pub night_mode: Option<bool>,
    /// Right-hand-drive vehicle (moves the CarPlay dock).
    pub right_hand_drive: bool,
    /// What the phone is told drives the screen. The arrow keys, Enter and Escape play
    /// the knob in every mode.
    pub input: DisplayInput,
    /// `width` or `height` came from the configuration file or the saved settings. When
    /// neither did and the window fills a screen without a desktop, the screen's own
    /// resolution is used.
    #[serde(skip)]
    pub size_chosen: bool,
    /// The size before the settings saved on the screen: what "Automatic" there goes back
    /// to. Set by [`Config::discover`].
    #[serde(skip)]
    pub base_size: Option<BaseSize>,
}

/// The screen size from the configuration file or the defaults, before the settings saved
/// on the screen.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BaseSize {
    pub width: u16,
    pub height: u16,
    /// The configuration file set it ([`DisplayConfig::size_chosen`]).
    pub chosen: bool,
}

/// `display.input`: the screen's main input, as declared to the phone.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DisplayInput {
    /// Touch when the window found a touchscreen or there is no window; otherwise a knob
    /// first (keyboard, remote or rotary controller), touch as well.
    #[default]
    Auto,
    /// A touchscreen (a knob is declared as well).
    Touch,
    /// A knob first, touch as well: CarPlay shows a focus highlight from the start. For a
    /// keyboard, remote or rotary controller.
    Knob,
    /// Only a knob: CarPlay also offers its knob keyboard for text.
    KnobOnly,
}

impl DisplayInput {
    /// The input mode to declare, given whether the window found a touchscreen (`None`
    /// without a window).
    pub fn resolve(self, touchscreen: Option<bool>) -> carplay_airplay::info::InputMode {
        use carplay_airplay::info::InputMode;
        match self {
            Self::Auto if touchscreen == Some(false) => InputMode::Knob,
            Self::Auto | Self::Touch => InputMode::Touch,
            Self::Knob => InputMode::Knob,
            Self::KnobOnly => InputMode::KnobOnly,
        }
    }
}

impl Default for DisplayConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            width: 1024,
            height: 600,
            width_mm: None,
            height_mm: None,
            fps: 60,
            fullscreen: false,
            night_mode: None,
            right_hand_drive: false,
            input: DisplayInput::Auto,
            size_chosen: false,
            base_size: None,
        }
    }
}

impl DisplayConfig {
    /// Physical size in millimetres, derived at 160 dpi when not configured.
    pub fn physical_mm(&self) -> (u16, u16) {
        let derive = |pixels: u16| -> u16 {
            u16::try_from(u32::from(pixels) * 254 / 1600)
                .unwrap_or(u16::MAX)
                .max(1)
        };
        (
            self.width_mm.unwrap_or_else(|| derive(self.width)),
            self.height_mm.unwrap_or_else(|| derive(self.height)),
        )
    }
}

/// `[audio]`.
#[derive(Debug, Clone, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct AudioConfig {
    /// Play audio from the phone.
    pub playback: bool,
    /// Capture the microphone for calls and Siri.
    pub microphone: bool,
}

impl Default for AudioConfig {
    fn default() -> Self {
        Self {
            playback: true,
            microphone: true,
        }
    }
}

/// `[host_app]`: the receiver's own app in the CarPlay dock (CarPlay calls it the OEM app).
/// Tapping it shows the receiver's home screen, with "Back to CarPlay" and "Disconnect".
#[derive(Debug, Clone, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct HostAppConfig {
    /// Show the icon.
    pub enabled: bool,
    /// Label under the icon. Default: the receiver's name.
    pub label: Option<String>,
    /// A square PNG for the icon (at most 1024 pixels and 1 MiB). Default: a built-in
    /// `>_` icon at 120, 180 and 256 pixels.
    pub icon: Option<PathBuf>,
}

impl Default for HostAppConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            label: None,
            icon: None,
        }
    }
}

/// Largest host app icon accepted, in pixels per side.
const MAX_ICON_PIXELS: u32 = 1024;
/// Largest host app icon file accepted.
const MAX_ICON_BYTES: u64 = 1024 * 1024;

/// The built-in host app icon (`assets/make_host_icon.py`).
const BUILT_IN_ICONS: [(&[u8], u16); 3] = [
    (include_bytes!("../assets/host-icon-120.png"), 120),
    (include_bytes!("../assets/host-icon-180.png"), 180),
    (include_bytes!("../assets/host-icon-256.png"), 256),
];

impl HostAppConfig {
    /// The label shown under the icon: the configured one, else `name`.
    pub fn label<'a>(&'a self, name: &'a str) -> &'a str {
        self.label.as_deref().unwrap_or(name)
    }

    /// Reads the configured icon file, if the icon is shown, as [`Self::oem_app`] does once
    /// the network is up: checked with the configuration, a file that cannot be used is a
    /// configuration error, not a network start that fails each time it is tried.
    pub fn check_icon(&self) -> Result<()> {
        match &self.icon {
            Some(path) if self.enabled => load_icon(path).map(drop),
            _ => Ok(()),
        }
    }

    /// What `/info` advertises, or `None` when the icon is disabled. Reads the configured
    /// icon file. `name` is the default label (the receiver's name without its code).
    pub fn oem_app(&self, name: &str) -> Result<Option<OemApp>> {
        if !self.enabled {
            return Ok(None);
        }
        let icons = match &self.icon {
            Some(path) => vec![load_icon(path)?],
            None => BUILT_IN_ICONS
                .iter()
                .map(|(png, size)| OemIcon {
                    png: png.to_vec(),
                    width: *size,
                    height: *size,
                    prerendered: true,
                })
                .collect(),
        };
        Ok(Some(OemApp {
            visible: true,
            label: self.label(name).to_owned(),
            icons,
        }))
    }
}

fn load_icon(path: &Path) -> Result<OemIcon> {
    use std::io::Read as _;

    let context = || format!("host_app.icon {}", path.display());
    let meta = std::fs::metadata(path).with_context(context)?;
    // A device or a FIFO has no size to check, and may never end (`/dev/zero`).
    if !meta.is_file() {
        bail!("{}: not a regular file", context());
    }
    let size = meta.len();
    if size > MAX_ICON_BYTES {
        bail!("{}: {size} bytes is over the 1 MiB limit", context());
    }
    // At most one byte past the limit, should the file have grown since.
    let mut png = Vec::new();
    std::fs::File::open(path)
        .and_then(|file| file.take(MAX_ICON_BYTES + 1).read_to_end(&mut png))
        .with_context(context)?;
    if u64::try_from(png.len()).unwrap_or(u64::MAX) > MAX_ICON_BYTES {
        bail!("{}: over the 1 MiB limit", context());
    }
    let (width, height) =
        png_size(&png).with_context(|| format!("{}: not a PNG file", context()))?;
    if width == 0 || height == 0 || width > MAX_ICON_PIXELS || height > MAX_ICON_PIXELS {
        bail!(
            "{}: {width}x{height} is outside 1 to {MAX_ICON_PIXELS} pixels per side",
            context()
        );
    }
    if width != height {
        tracing::warn!(
            width,
            height,
            "{}: not square; the phone may crop it",
            context()
        );
    }
    Ok(OemIcon {
        png,
        // Both are at most MAX_ICON_PIXELS.
        width: u16::try_from(width).unwrap_or(u16::MAX),
        height: u16::try_from(height).unwrap_or(u16::MAX),
        prerendered: true,
    })
}

/// Width and height from a PNG's IHDR chunk.
fn png_size(data: &[u8]) -> Option<(u32, u32)> {
    const SIGNATURE: &[u8] = b"\x89PNG\r\n\x1a\n";
    if data.get(..8)? != SIGNATURE || data.get(12..16)? != b"IHDR" {
        return None;
    }
    let word = |at: usize| Some(u32::from_be_bytes(data.get(at..at + 4)?.try_into().ok()?));
    Some((word(16)?, word(20)?))
}

/// Where the MFi identity is loaded from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum IdentitySource {
    /// A directory holding `certificate.p7b` and `identity.pk8`.
    Dir(PathBuf),
    /// The identity compiled into the binary.
    Embedded,
}

impl std::fmt::Display for IdentitySource {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Dir(dir) => write!(f, "{}", dir.display()),
            Self::Embedded => f.write_str(carplay_mfi::embedded::SOURCE.describe()),
        }
    }
}

/// Name used when none is configured.
pub const DEFAULT_NAME: &str = "CarPlay";
/// Access point address used when none is configured.
pub const DEFAULT_AP_ADDRESS: Ipv4Addr = Ipv4Addr::new(10, 122, 81, 1);
/// Channel used with `wifi.band_2ghz` and no `wifi.channel`.
pub const DEFAULT_CHANNEL_2GHZ: u8 = 6;

impl Config {
    /// Reads and validates a configuration file.
    pub fn load(path: &Path) -> Result<Self> {
        let text =
            std::fs::read_to_string(path).with_context(|| format!("reading {}", path.display()))?;
        Self::parse(path, &text)
    }

    /// Parses and validates `text`, the configuration file at `path`.
    fn parse(path: &Path, text: &str) -> Result<Self> {
        let mut config: Self =
            toml::from_str(text).with_context(|| format!("parsing {}", path.display()))?;
        for (key, why) in config.retired_keys() {
            tracing::warn!(file = %path.display(), "{key} is no longer used and is ignored: {why}");
        }
        config.validate()?;
        config
            .host_app
            .check_icon()
            .with_context(|| path.display().to_string())?;
        config.display.size_chosen = text
            .parse::<toml::Table>()
            .ok()
            .and_then(|table| table.get("display")?.as_table().cloned())
            .is_some_and(|display| display.contains_key("width") || display.contains_key("height"));
        Ok(config)
    }

    /// Loads `explicit` if given, else the first default path that exists, else defaults,
    /// then puts the settings saved on the receiver's screen (`settings.toml` in the state
    /// directory) over it. Returns the configuration and the file it came from.
    pub fn discover(explicit: Option<&Path>) -> Result<(Self, Option<PathBuf>)> {
        let (mut config, path) = Self::discover_file(explicit)?;
        config.apply_saved_settings();
        if let Some(code) = crate::state::name_code(&config.state_dir()) {
            config.set_name_code(&code);
        }
        Ok((config, path))
    }

    fn discover_file(explicit: Option<&Path>) -> Result<(Self, Option<PathBuf>)> {
        if let Some(path) = explicit {
            return Ok((Self::load(path)?, Some(path.to_owned())));
        }
        for candidate in DEFAULT_CONFIG_PATHS {
            let path = Path::new(candidate);
            if let Some(text) = read_found(path)? {
                return Ok((Self::parse(path, &text)?, Some(path.to_owned())));
            }
        }
        Ok((Self::default(), None))
    }

    /// Applies `settings.toml` from the state directory. A file that cannot be read, or
    /// that would make the configuration invalid, is ignored with a warning.
    fn apply_saved_settings(&mut self) {
        self.display.base_size = Some(BaseSize {
            width: self.display.width,
            height: self.display.height,
            chosen: self.display.size_chosen,
        });
        let dir = self.state_dir();
        match crate::settings::Saved::load(&dir) {
            Ok(Some(saved)) => {
                let mut next = self.clone();
                saved.apply(&mut next);
                match next.validate() {
                    Ok(()) => {
                        tracing::info!(
                            settings = %dir.join(crate::settings::SETTINGS_FILE_NAME).display(),
                            "applied the settings saved on the screen"
                        );
                        *self = next;
                    }
                    Err(err) => tracing::warn!("ignoring the saved settings: {err:#}"),
                }
            }
            Ok(None) => {}
            Err(err) => tracing::warn!("ignoring the saved settings: {err:#}"),
        }
    }

    /// Settings of older versions that the file still has, each with why it is ignored.
    pub fn retired_keys(&self) -> Vec<(&'static str, &'static str)> {
        let mut keys = Vec::new();
        if self.bluetooth.retired_discoverable.is_some() {
            keys.push((
                "bluetooth.discoverable",
                "iPhones find the receiver over Bluetooth only while pairing is open (from \
                 the start until the first iPhone pairs, then after \"Pair a new iPhone\" on \
                 the screen or `carplay pair`)",
            ));
        }
        if self.wifi.retired_virtual_interface.is_some() {
            keys.push((
                "wifi.virtual_interface",
                "the virtual interface is always carplay0, which the udev rule from \
                 `carplay setup` keeps NetworkManager away from",
            ));
        }
        if self.retired_vehicle.is_some() {
            keys.push((
                "[vehicle]",
                "the phone is told manufacturer carplay-rs, model Linux",
            ));
        }
        keys
    }

    /// Checks values that the type system does not.
    pub fn validate(&self) -> Result<()> {
        let name = self.name();
        // The rule the settings screen applies.
        if carplay_ui::name_problem(name).is_some() {
            bail!("name must be 1 to 32 bytes, not only spaces, got {name:?}");
        }
        // What hostapd and wpa_supplicant accept (`ApConfig::validate`).
        if let Some(passphrase) = &self.wifi.passphrase
            && !((8..=63).contains(&passphrase.len())
                && passphrase.bytes().all(|b| (0x20..=0x7e).contains(&b)))
        {
            bail!("wifi.passphrase must be 8 to 63 printable ASCII characters");
        }
        if let Some(ssid) = &self.wifi.ssid
            && (ssid.is_empty() || ssid.len() > 32)
        {
            bail!("wifi.ssid must be 1 to 32 bytes");
        }
        if let Some(ssid) = &self.wifi.shared.ssid
            && (ssid.is_empty() || ssid.len() > 32)
        {
            bail!("wifi.shared.ssid must be 1 to 32 bytes");
        }
        if let Some(passphrase) = &self.wifi.shared.passphrase
            && let Some(problem) = carplay_iap2::shared_network::passphrase_problem(passphrase)
        {
            bail!("wifi.shared.passphrase: {problem}");
        }
        if let Some(country) = &self.wifi.country
            && !(country.len() == 2 && country.bytes().all(|b| b.is_ascii_uppercase()))
        {
            bail!("wifi.country must be two upper-case letters, e.g. US");
        }
        if let Some(address) = self.wifi.address
            && (address.is_loopback()
                || address.is_multicast()
                || address.is_unspecified()
                || address.octets()[3] == 0
                || address.octets()[3] == 255)
        {
            bail!("wifi.address {address} is not a usable host address");
        }
        let d = &self.display;
        if d.width < 320 || d.height < 240 || d.width > 3840 || d.height > 2160 {
            bail!(
                "display size {}x{} is outside 320x240 to 3840x2160",
                d.width,
                d.height
            );
        }
        if d.fps != 30 && d.fps != 60 {
            bail!("display.fps must be 30 or 60");
        }
        if matches!(d.width_mm, Some(0)) || matches!(d.height_mm, Some(0)) {
            bail!("display.width_mm and height_mm must be positive");
        }
        let label = self.host_label();
        if label.is_empty() || label.len() > 32 {
            bail!("host_app.label must be 1 to 32 bytes, got {label:?}");
        }
        Ok(())
    }

    /// The configured name, else `CarPlay-` and this install's name code, else `CarPlay`.
    pub fn name(&self) -> &str {
        self.name
            .as_deref()
            .or(self.default_name.as_deref())
            .unwrap_or(DEFAULT_NAME)
    }

    /// The name without this install's code: the configured name, else `CarPlay`. For the
    /// icon on the phone's CarPlay home screen, where the code only clutters the label.
    pub fn short_name(&self) -> &str {
        self.name.as_deref().unwrap_or(DEFAULT_NAME)
    }

    /// The label under the host screen's icon on the phone (`host_app.label`, else
    /// [`Self::short_name`]).
    pub fn host_label(&self) -> &str {
        self.host_app.label(self.short_name())
    }

    /// Makes the default name `CarPlay-` and `code`, this install's name code (state).
    pub fn set_name_code(&mut self, code: &str) {
        self.default_name = Some(format!("{DEFAULT_NAME}-{code}"));
    }

    /// Whether the default name carries this install's code yet.
    pub fn has_name_code(&self) -> bool {
        self.default_name.is_some()
    }

    /// The Wi-Fi network name when `wifi.ssid` is not set: the receiver's name, so the
    /// iPhone sees one name over Bluetooth and Wi-Fi (both allow 32 bytes, as the name
    /// does).
    pub fn default_ssid(&self) -> String {
        self.name().to_owned()
    }

    /// The band and channel set by `wifi.channel` or `wifi.band_2ghz` (channel 6 unless
    /// `wifi.channel` says otherwise), with the keys that set them; `None` when the
    /// receiver chooses.
    pub fn channel_override(&self) -> Option<(carplay_net::ap::Band, u8, String)> {
        use carplay_net::ap::Band;
        match (self.wifi.band_2ghz, self.wifi.channel) {
            (false, None) => None,
            (false, Some(channel)) => {
                Some((Band::FiveGhz, channel, format!("wifi.channel = {channel}")))
            }
            (true, None) => Some((
                Band::TwoPointFourGhz,
                DEFAULT_CHANNEL_2GHZ,
                "wifi.band_2ghz".to_owned(),
            )),
            (true, Some(channel)) => Some((
                Band::TwoPointFourGhz,
                channel,
                format!("wifi.band_2ghz and wifi.channel = {channel}"),
            )),
        }
    }

    /// The access point address.
    pub fn ap_address(&self) -> Ipv4Addr {
        self.wifi.address.unwrap_or(DEFAULT_AP_ADDRESS)
    }

    /// Where the MFi identity comes from: `identity_dir` if set, else the identity
    /// embedded in the binary.
    pub fn identity_source(&self) -> IdentitySource {
        self.identity_dir
            .clone()
            .map_or(IdentitySource::Embedded, IdentitySource::Dir)
    }

    /// Loads the MFi identity from [`Config::identity_source`].
    pub fn load_identity(&self) -> Result<(carplay_mfi::Identity, IdentitySource)> {
        let source = self.identity_source();
        let identity = match &source {
            IdentitySource::Dir(dir) => carplay_mfi::Identity::load_dir(dir)
                .with_context(|| format!("loading the MFi identity from {}", dir.display()))?,
            IdentitySource::Embedded => carplay_mfi::embedded::identity()
                .context("loading the MFi identity embedded in the binary")?,
        };
        Ok((identity, source))
    }

    /// The state directory: configured, `$STATE_DIRECTORY` (systemd), `/var/lib/carplay`
    /// when running as root, else `$XDG_STATE_HOME/carplay` or `~/.local/state/carplay`.
    pub fn state_dir(&self) -> PathBuf {
        if let Some(dir) = &self.state_dir {
            return dir.clone();
        }
        if let Some(dir) = std::env::var_os("STATE_DIRECTORY") {
            return PathBuf::from(dir);
        }
        if is_root() {
            return PathBuf::from(crate::state::ROOT_STATE_DIR);
        }
        if let Some(dir) = std::env::var_os("XDG_STATE_HOME") {
            return PathBuf::from(dir).join("carplay");
        }
        if let Some(home) = std::env::var_os("HOME") {
            return PathBuf::from(home).join(".local/state/carplay");
        }
        PathBuf::from(".carplay-state")
    }
}

/// The text of the configuration file at `path`, a place the default search looks
/// ([`DEFAULT_CONFIG_PATHS`]), or `None` if there is none or it must not be used. The first
/// is relative to the current directory, which may be anyone's (`cd /tmp && sudo carplay
/// forget`), so a file there is used only if it is a regular file that no one but the user
/// who ran the program, or root, can have written ([`distrust`]); otherwise it is skipped
/// with a warning. A path given with `--config` is the user's own choice and not checked.
///
/// # Errors
///
/// If a regular file is there but cannot be read.
fn read_found(path: &Path) -> Result<Option<String>> {
    use std::io::Read as _;

    let skip = |why: &str| {
        tracing::warn!(
            "ignoring {}: {why} (name it with --config to use it anyway)",
            path.display()
        );
    };
    let Ok(meta) = std::fs::metadata(path) else {
        return Ok(None);
    };
    if !meta.is_file() {
        skip("it is not a regular file");
        return Ok(None);
    }
    let context = || format!("reading {}", path.display());
    let mut options = std::fs::OpenOptions::new();
    options.read(true);
    // A FIFO swapped in since opens at once, rather than waiting for a writer, and is
    // refused below.
    #[cfg(target_os = "linux")]
    std::os::unix::fs::OpenOptionsExt::custom_flags(&mut options, nix::libc::O_NONBLOCK);
    let mut file = options.open(path).with_context(context)?;
    // What is read is the file looked at, even if the name is changed in between.
    if let Some(why) = found_file_problem(&file.metadata().with_context(context)?) {
        skip(&why);
        return Ok(None);
    }
    let mut text = String::new();
    file.read_to_string(&mut text).with_context(context)?;
    Ok(Some(text))
}

/// Why the configuration file described by `meta`, found by the default search, must not
/// be used, if so.
#[cfg(target_os = "linux")]
fn found_file_problem(meta: &std::fs::Metadata) -> Option<String> {
    use std::os::unix::fs::MetadataExt as _;

    let trusted = trusted_owners(
        nix::unistd::getuid().as_raw(),
        nix::unistd::geteuid().as_raw(),
        |name| std::env::var(name).ok(),
    );
    distrust(
        FileFacts {
            regular: meta.is_file(),
            uid: meta.uid(),
            gid: meta.gid(),
            mode: meta.mode(),
        },
        &trusted,
        owners_private_group,
    )
}

/// The receiver runs on Linux only; elsewhere a regular file is used.
#[cfg(not(target_os = "linux"))]
fn found_file_problem(meta: &std::fs::Metadata) -> Option<String> {
    (!meta.is_file()).then(|| "it is not a regular file".to_owned())
}

/// Whether the group `gid` is the private group of the user `uid` (named after that user,
/// the user's own primary group, no other member listed), as distributions with user
/// private groups make one for every user. Their umask 002 makes a user's new files
/// writable by that group, which is only the user.
#[cfg(target_os = "linux")]
fn owners_private_group(uid: u32, gid: u32) -> bool {
    use nix::unistd::{Gid, Group, Uid, User};

    let (Ok(Some(user)), Ok(Some(group))) = (
        User::from_uid(Uid::from_raw(uid)),
        Group::from_gid(Gid::from_raw(gid)),
    ) else {
        return false;
    };
    user.gid == group.gid && group.name == user.name && group.mem.iter().all(|m| *m == user.name)
}

/// Who may own a configuration file the default search finds: root, the user running the
/// program (real `uid` and effective `euid`), and, when running as root, the user who
/// ran sudo or pkexec, from the `SUDO_UID` and `PKEXEC_UID` they set (`env`). As anyone
/// else, those variables are the user's own to set and name nobody else.
fn trusted_owners(uid: u32, euid: u32, env: impl Fn(&str) -> Option<String>) -> Vec<u32> {
    let mut owners = vec![0, uid, euid];
    if euid == 0 {
        owners.extend(
            ["SUDO_UID", "PKEXEC_UID"]
                .into_iter()
                .filter_map(|name| env(name)?.trim().parse::<u32>().ok()),
        );
    }
    owners
}

/// What [`distrust`] looks at.
#[derive(Debug, Clone, Copy)]
struct FileFacts {
    regular: bool,
    uid: u32,
    gid: u32,
    mode: u32,
}

/// Why a configuration file the default search found must not be used, if so: it is not
/// a regular file, it belongs to someone not in `trusted`, or users other than its owner
/// may write to it. A file its group may write to is used when that group is its owner's
/// private group (`private_group(uid, gid)`), as on distributions with user private groups.
fn distrust(
    file: FileFacts,
    trusted: &[u32],
    private_group: impl FnOnce(u32, u32) -> bool,
) -> Option<String> {
    let mode = file.mode & 0o7777;
    if !file.regular {
        Some("it is not a regular file".to_owned())
    } else if !trusted.contains(&file.uid) {
        Some(format!(
            "it belongs to another user (ID {}), not to the user who ran this or root",
            file.uid
        ))
    } else if mode & 0o002 != 0 {
        Some(format!("every user may write to it (mode {mode:o})"))
    } else if mode & 0o020 != 0 && !private_group(file.uid, file.gid) {
        Some(format!(
            "the members of its group (ID {}) may write to it (mode {mode:o})",
            file.gid
        ))
    } else {
        None
    }
}

/// Whether the process runs as root.
pub fn is_root() -> bool {
    // `id -u` would need a subprocess; the effective UID is visible in /proc on Linux.
    std::fs::read_to_string("/proc/self/status")
        .ok()
        .and_then(|status| {
            status
                .lines()
                .find_map(|line| line.strip_prefix("Uid:"))
                .and_then(|ids| ids.split_whitespace().nth(1).map(|euid| euid == "0"))
        })
        .unwrap_or(false)
}

/// An example configuration with every setting and its default, for `carplay config`.
pub const EXAMPLE: &str = r#"# carplay.toml: every setting is optional; the values shown are the defaults.

# Name shown on the iPhone (Bluetooth, the Wi-Fi network, CarPlay). Default: CarPlay- and
# five letters and digits made at the first start, so each install has its own.
# name = "CarPlay-7K2QX"

# Directory with certificate.p7b and identity.pk8, used instead of the identity embedded
# at build time.
# identity_dir = "/path/to/identity"

# Pairing state. Default: /var/lib/carplay as root, else ~/.local/state/carplay.
# state_dir = "/var/lib/carplay"

[wifi]
# interface = "wlan0"        # default: one not connected to a network, else the first;
#                            #   with mode = "shared", the one carrying the default route
# mode = "auto"              # auto (the normal case): the receiver's own network; if the
#                            #   interface is connected to a network, it runs beside it on
#                            #   a virtual interface on the same channel, so the host stays
#                            #   online. If this computer cannot run one (no Wi-Fi
#                            #   interface, no AP program, Wi-Fi off, or it fails to
#                            #   start), the WPA2 network the computer is on, when its
#                            #   password is known. Advanced, no fallback: "dedicated"
#                            #   (always the interface itself; a connection on it is
#                            #   dropped), "virtual" (always beside it), "shared" (always
#                            #   the computer's network; see [wifi.shared])
# backend = "auto"           # auto (hostapd if installed, else wpa_supplicant), hostapd,
#                            #   wpa_supplicant
# ssid = "CarPlay-7K2QX"     # default: the name, as on Bluetooth
# passphrase = "..."         # default: generated once, kept in the state directory
# channel = 36               # default: chosen from what the radio may use under its
#                            #   regulatory rules: 36, else another 5 GHz channel
#                            #   without radar detection (149 first), else 2.4 GHz 6,
#                            #   1 or 11; beside a connected interface, the network's
#                            #   channel
# band_2ghz = false          # true: 2.4 GHz, channel 6 unless channel is set (the
#                            #   receiver picks 2.4 GHz by itself when 5 GHz is closed)
# country = "US"             # regulatory country for the access point; default: the
#                            #   kernel's regulatory domain, else the time zone's
#                            #   country, else US (a guess; the log and check say so)
# address = "10.122.81.1"    # access point address; DHCP serves the rest of the /24

# The computer's network that the iPhone is sent to (mode = "shared", or auto's fallback).
[wifi.shared]
# ssid = "Home"              # default: the Wi-Fi network the host is on; on Ethernet, the
#                            #   iPhone is asked (once; the answer is kept in the state)
# passphrase = "..."         # default: read from NetworkManager (as root), else the
#                            #   iPhone is asked (once; iOS asks its user to allow it)
# bonjour = false            # also advertise _airplay._tcp on the network

[bluetooth]
# enabled = true
# adapter = "hci0"           # default: BlueZ's default adapter

[display]
# enabled = true             # false runs headless
# width = 1024
# height = 600
# width_mm = 162             # default: derived at 160 dpi
# height_mm = 95
# fps = 60                   # 30 or 60
# fullscreen = false
# night_mode = false         # CarPlay's night mode (dark maps); unset: day. The receiver's
#                            #   own screen is dark unless this is false.
# right_hand_drive = false
# input = "auto"             # touch when there is a touchscreen, else "knob" (CarPlay shows
#                            #   its focus highlight); "touch", "knob", or "knob_only" (no
#                            #   touchscreen at all). The arrow keys, Enter and Escape (held:
#                            #   this screen) always work.

[audio]
# playback = true
# microphone = true

# The receiver's own app in the CarPlay dock. Tapping it shows the receiver's home screen,
# with Back to CarPlay and Disconnect.
[host_app]
# enabled = true
# label = "CarPlay"          # default: the receiver's name without its code
# icon = "/etc/carplay/icon.png"   # square PNG, up to 1024 px; default: built-in ">_" icon
"#;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn defaults_are_valid() {
        let config = Config::default();
        config.validate().unwrap();
        assert_eq!(config.name(), "CarPlay");
        // With this install's code, the default name is its own; the network carries it.
        let mut coded = config.clone();
        coded.set_name_code("7K2QX");
        assert_eq!(coded.name(), "CarPlay-7K2QX");
        assert_eq!(coded.default_ssid(), "CarPlay-7K2QX");
        // The icon on the phone's CarPlay home screen leaves the code out.
        assert_eq!(coded.host_label(), "CarPlay");
        coded.name = Some("Van".to_owned());
        assert_eq!(coded.name(), "Van", "a chosen name stays");
        assert_eq!(coded.default_ssid(), "Van");
        assert_eq!(coded.host_label(), "Van");
        coded.host_app.label = Some("Radio".to_owned());
        assert_eq!(coded.host_label(), "Radio");
        assert_eq!(config.channel_override(), None);
        assert_eq!(config.display.physical_mm(), (162, 95));
    }

    #[test]
    fn example_parses_to_defaults() {
        let config: Config = toml::from_str(EXAMPLE).unwrap();
        config.validate().unwrap();
        assert!(config.bluetooth.enabled);
        assert_eq!(config.retired_keys(), []);
        assert!(config.display.enabled);
    }

    #[test]
    fn retired_keys_still_load_and_are_named() {
        for value in ["\"always\"", "\"when_pairing\"", "true"] {
            let config: Config =
                toml::from_str(&format!("[bluetooth]\ndiscoverable = {value}")).unwrap();
            config.validate().unwrap();
            let keys: Vec<_> = config.retired_keys().iter().map(|(key, _)| *key).collect();
            assert_eq!(keys, ["bluetooth.discoverable"]);
        }
        let config: Config = toml::from_str("[wifi]\nvirtual_interface = \"cp1\"").unwrap();
        let keys: Vec<_> = config.retired_keys().iter().map(|(key, _)| *key).collect();
        assert_eq!(keys, ["wifi.virtual_interface"]);
        let config: Config = toml::from_str("[vehicle]\nmodel = \"Van\"").unwrap();
        let keys: Vec<_> = config.retired_keys().iter().map(|(key, _)| *key).collect();
        assert_eq!(keys, ["[vehicle]"]);
        assert!(toml::from_str::<Config>("[bluetooth]\nbogus = 1").is_err());
    }

    #[test]
    fn display_input_values() {
        use carplay_airplay::info::InputMode;
        assert_eq!(Config::default().display.input, DisplayInput::Auto);
        // Auto: a knob first only when a window found no touchscreen.
        assert_eq!(DisplayInput::Auto.resolve(Some(true)), InputMode::Touch);
        assert_eq!(DisplayInput::Auto.resolve(Some(false)), InputMode::Knob);
        assert_eq!(DisplayInput::Auto.resolve(None), InputMode::Touch);
        for (text, want) in [
            ("auto", InputMode::Touch),
            ("touch", InputMode::Touch),
            ("knob", InputMode::Knob),
            ("knob_only", InputMode::KnobOnly),
        ] {
            let config: Config = toml::from_str(&format!("[display]\ninput = \"{text}\"")).unwrap();
            assert_eq!(config.display.input.resolve(Some(true)), want);
        }
        assert!(toml::from_str::<Config>("[display]\ninput = \"mouse\"").is_err());
    }

    #[test]
    fn display_size_chosen_only_when_set() {
        let dir = std::env::temp_dir().join(format!("carplay-size-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("carplay.toml");
        std::fs::write(&file, "name = \"Car\"\n").unwrap();
        assert!(!Config::load(&file).unwrap().display.size_chosen);
        std::fs::write(&file, "[display]\nwidth = 1024\nheight = 600\n").unwrap();
        assert!(Config::load(&file).unwrap().display.size_chosen);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn parses_settings_and_rejects_bad_values() {
        let config: Config = toml::from_str(
            r#"
            name = "Test Car"
            [wifi]
            channel = 149
            passphrase = "correct horse"
            address = "192.168.50.1"
            [display]
            width = 1280
            height = 720
            fps = 30
            "#,
        )
        .unwrap();
        config.validate().unwrap();
        assert_eq!(
            config.channel_override(),
            Some((
                carplay_net::ap::Band::FiveGhz,
                149,
                "wifi.channel = 149".to_owned()
            ))
        );
        let two: Config = toml::from_str("[wifi]\nband_2ghz = true").unwrap();
        assert_eq!(
            two.channel_override(),
            Some((
                carplay_net::ap::Band::TwoPointFourGhz,
                6,
                "wifi.band_2ghz".to_owned()
            ))
        );
        assert_eq!(config.ap_address(), Ipv4Addr::new(192, 168, 50, 1));

        let short: Config = toml::from_str("[wifi]\npassphrase = \"short\"").unwrap();
        assert!(short.validate().is_err());
        // The access point refuses these when it starts; the configuration refuses them
        // first, so `carplay check` says so.
        for passphrase in ["p\u{e4}sswort123", "tab\there123", "line\nbreak123"] {
            let config = Config {
                wifi: WifiConfig {
                    passphrase: Some(passphrase.to_owned()),
                    ..WifiConfig::default()
                },
                ..Config::default()
            };
            assert!(config.validate().is_err(), "{passphrase:?}");
        }
        // As the settings screen: a name needs more than spaces.
        for (name, valid) in [("   ", false), (" Van ", true), ("", false)] {
            let config = Config {
                name: Some(name.to_owned()),
                ..Config::default()
            };
            assert_eq!(config.validate().is_ok(), valid, "{name:?}");
            assert_eq!(carplay_ui::name_problem(name).is_none(), valid, "{name:?}");
        }
        let fps: Config = toml::from_str("[display]\nfps = 45").unwrap();
        assert!(fps.validate().is_err());
        let country: Config = toml::from_str("[wifi]\ncountry = \"usa\"").unwrap();
        assert!(country.validate().is_err());
        assert!(toml::from_str::<Config>("bogus = 1").is_err());
    }

    #[test]
    fn host_app_defaults_to_the_built_in_icons() {
        let app = Config::default()
            .host_app
            .oem_app("My Car")
            .unwrap()
            .unwrap();
        assert_eq!(app.label, "My Car");
        let sizes: Vec<_> = app.icons.iter().map(|i| (i.width, i.height)).collect();
        assert_eq!(sizes, [(120, 120), (180, 180), (256, 256)]);
        for icon in &app.icons {
            let size = u32::from(icon.width);
            assert_eq!(
                png_size(&icon.png),
                Some((size, size)),
                "built-in PNG header"
            );
        }
        let off: Config = toml::from_str("[host_app]\nenabled = false").unwrap();
        assert!(off.host_app.oem_app("CarPlay").unwrap().is_none());
        let long: Config =
            toml::from_str(&format!("[host_app]\nlabel = \"{}\"", "x".repeat(33))).unwrap();
        assert!(long.validate().is_err());
    }

    #[test]
    fn a_found_file_is_used_only_if_no_one_else_can_have_written_it() {
        let file = |uid, gid, mode| FileFacts {
            regular: true,
            uid,
            gid,
            mode,
        };
        let me = [0, 1000, 1000];
        let private = |uid, gid| (uid, gid) == (1000, 1000);
        assert_eq!(distrust(file(1000, 1000, 0o100_644), &me, private), None);
        assert_eq!(distrust(file(0, 0, 0o644), &me, private), None, "root's");
        // Planted in a directory everyone may write to, such as /tmp.
        let planted = distrust(file(1001, 1001, 0o644), &me, private).unwrap();
        assert!(planted.contains("another user (ID 1001)"), "{planted}");
        let open = distrust(file(1000, 1000, 0o666), &me, private).unwrap();
        assert!(
            open.contains("every user may write to it (mode 666)"),
            "{open}"
        );
        // umask 002 with user private groups: only the user is in the group.
        assert_eq!(distrust(file(1000, 1000, 0o664), &me, private), None);
        let shared = distrust(file(1000, 100, 0o664), &me, private).unwrap();
        assert!(shared.contains("its group (ID 100)"), "{shared}");
        let fifo = FileFacts {
            regular: false,
            ..file(1000, 1000, 0o644)
        };
        assert!(distrust(fifo, &me, private).is_some());

        // As root through sudo or pkexec, the user who ran it; as a user, nobody else.
        let env = |name: &str| match name {
            "SUDO_UID" => Some("1000".to_owned()),
            "PKEXEC_UID" => Some(" 1002\n".to_owned()),
            _ => None,
        };
        let root = trusted_owners(0, 0, env);
        assert!(root.contains(&1000) && root.contains(&1002), "{root:?}");
        let user = trusted_owners(1001, 1001, env);
        assert!(!user.contains(&1000) && !user.contains(&1002), "{user:?}");
        assert!(user.contains(&1001) && user.contains(&0), "{user:?}");
        assert_eq!(trusted_owners(0, 0, |_| Some("me".to_owned())), [0, 0, 0]);
    }

    #[cfg(unix)]
    #[test]
    fn found_files_are_read_and_checked() {
        use std::os::unix::fs::PermissionsExt as _;

        let dir = std::env::temp_dir().join(format!("carplay-found-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("carplay.toml");
        assert_eq!(read_found(&path).unwrap(), None, "none there");
        std::fs::write(&path, "name = \"Van\"\n").unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o644)).unwrap();
        assert_eq!(
            read_found(&path).unwrap().as_deref(),
            Some("name = \"Van\"\n")
        );
        assert_eq!(read_found(&dir).unwrap(), None, "a directory");
        // Anyone could have written it.
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o666)).unwrap();
        #[cfg(target_os = "linux")]
        assert_eq!(read_found(&path).unwrap(), None);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn host_app_icon_file_is_checked() {
        let dir = std::env::temp_dir().join(format!("carplay-icon-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let load = |name: &str, data: &[u8]| {
            let path = dir.join(name);
            std::fs::write(&path, data).unwrap();
            let config: Config = toml::from_str(&format!(
                "[host_app]\nlabel = \"Host\"\nicon = {:?}",
                path.display().to_string()
            ))
            .unwrap();
            config.host_app.oem_app("CarPlay")
        };
        let mut png = BUILT_IN_ICONS[2].0.to_vec();
        let app = load("ok.png", &png).unwrap().unwrap();
        assert_eq!(app.label, "Host");
        assert_eq!((app.icons.len(), app.icons[0].width), (1, 256));
        assert!(load("text.png", b"not an image").is_err());
        png[16..20].copy_from_slice(&4096u32.to_be_bytes());
        assert!(load("huge.png", &png).is_err());
        let missing: Config =
            toml::from_str("[host_app]\nicon = \"/nonexistent/icon.png\"").unwrap();
        assert!(missing.host_app.oem_app("CarPlay").is_err());
        // A device reports no size and never ends: refused, not read until memory runs out.
        let device: Config = toml::from_str("[host_app]\nicon = \"/dev/zero\"").unwrap();
        let err = device.host_app.oem_app("CarPlay").unwrap_err().to_string();
        assert!(err.ends_with("/dev/zero: not a regular file"), "{err}");

        // Loading the file checks it, before the network starts.
        let file = dir.join("carplay.toml");
        let text = dir.join("text.png");
        std::fs::write(
            &file,
            format!("[host_app]\nicon = {:?}\n", text.display().to_string()),
        )
        .unwrap();
        let err = format!("{:#}", Config::load(&file).unwrap_err());
        assert!(
            err.starts_with(&file.display().to_string()) && err.ends_with("not a PNG file"),
            "{err}"
        );
        std::fs::write(
            &file,
            format!(
                "[host_app]\nenabled = false\nicon = {:?}\n",
                text.display().to_string()
            ),
        )
        .unwrap();
        assert!(Config::load(&file).is_ok(), "not shown, not read");
        let _ = std::fs::remove_dir_all(&dir);
    }
}
