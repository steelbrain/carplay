//! The receiver's configuration as the app sends it (JSON), and what follows from it: the
//! CarPlay screen size, the host app icon, and the `/info` description.

use std::fmt::Write as _;
use std::net::IpAddr;
use std::path::Path;

use anyhow::{Context as _, Result, bail};
use carplay_airplay::info::{
    DisplayInfo, InputMode, MacAddress, OemApp, OemIcon, ReceiverInfo, default_audio_formats,
};
use carplay_airplay::knob::KnobLayout;
use carplay_hap::AccessoryIdentity;
use serde::{Deserialize, Serialize};

/// The AirPlay control port. Phones learn it from iAP2 and Bonjour; 7000 is what every
/// receiver uses.
pub const CONTROL_PORT: u16 = 7000;
/// Largest CarPlay screen the app asks for on its own (an override may go up to
/// [`MAX_WIDTH`] x [`MAX_HEIGHT`]). Phones and tablets have more pixels than CarPlay needs, and
/// the phone encodes every one of them.
pub const AUTO_MAX: (u32, u32) = (1920, 1080);
/// Size limits, as in the Linux receiver's configuration.
pub const MIN_WIDTH: u32 = 320;
/// See [`MIN_WIDTH`].
pub const MIN_HEIGHT: u32 = 240;
/// See [`MIN_WIDTH`].
pub const MAX_WIDTH: u32 = 3840;
/// See [`MIN_WIDTH`].
pub const MAX_HEIGHT: u32 = 2160;
/// Largest host app icon accepted, in pixels per side.
const MAX_ICON_PIXELS: u32 = 1024;
/// Largest host app icon file accepted.
const MAX_ICON_BYTES: u64 = 1024 * 1024;

/// Everything the app passes to [`crate::runtime::Receiver::start`].
#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
#[allow(clippy::struct_excessive_bools)] // Independent on/off settings from the app.
pub struct Config {
    /// Bluetooth name, Wi-Fi name stem, and the name the phone shows.
    pub name: String,
    /// Model reported to the phone.
    #[serde(default)]
    pub model: Option<String>,
    /// Manufacturer reported to the phone.
    #[serde(default)]
    pub manufacturer: Option<String>,
    /// The screen the app runs on, and any override.
    pub display: DisplayConfig,
    /// Dark appearance.
    #[serde(default)]
    pub night_mode: bool,
    /// Right-hand-drive vehicle (moves the CarPlay dock).
    #[serde(default)]
    pub right_hand_drive: bool,
    /// The receiver's own app in the CarPlay dock.
    #[serde(default)]
    pub host_app: HostAppConfig,
    /// The Wi-Fi network the app created, if any.
    #[serde(default)]
    pub network: Option<NetworkConfig>,
    /// This device's Bluetooth address, when Android revealed it to the app. Without one the
    /// receiver uses a stored pseudo-address (see [`crate::state::State::bluetooth_address`]).
    #[serde(default)]
    pub bluetooth_address: Option<String>,
    /// Capture the microphone for calls and Siri. Without it the phone gets silence.
    #[serde(default = "yes")]
    pub microphone: bool,
    /// How the user drives CarPlay, as `/info` declares it.
    #[serde(default)]
    pub input_mode: InputModeConfig,
    /// What Left and Right do on a remote or keyboard.
    #[serde(default)]
    pub knob_layout: KnobLayoutConfig,
    /// Control port; `0` picks a free one (tests).
    #[serde(default = "control_port")]
    pub port: u16,
    /// Debug-level logging.
    #[serde(default)]
    pub verbose: bool,
}

fn yes() -> bool {
    true
}

fn control_port() -> u16 {
    CONTROL_PORT
}

/// The screen, as the app measures it.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct DisplayConfig {
    /// Window width in pixels (any orientation).
    pub width_pixels: u32,
    /// Window height in pixels.
    pub height_pixels: u32,
    /// Horizontal density in dots per inch (`DisplayMetrics.xdpi`).
    pub xdpi: f32,
    /// Vertical density in dots per inch.
    pub ydpi: f32,
    /// Frame rate to ask for: 30 or 60.
    #[serde(default = "default_fps")]
    pub fps: u8,
    /// CarPlay screen width to ask for instead of the automatic one.
    #[serde(default)]
    pub override_width: Option<u32>,
    /// CarPlay screen height to ask for instead of the automatic one.
    #[serde(default)]
    pub override_height: Option<u32>,
    /// Physical width to report, in millimetres, instead of the measured one.
    #[serde(default)]
    pub override_width_mm: Option<u32>,
    /// Physical height to report, in millimetres.
    #[serde(default)]
    pub override_height_mm: Option<u32>,
    /// The screen's diagonal in inches, for units that report a wrong density: the physical
    /// size then follows from the window's pixels and this diagonal (square pixels assumed).
    /// The millimetre overrides take precedence.
    #[serde(default)]
    pub override_diagonal_inches: Option<f32>,
}

/// Diagonals accepted for [`DisplayConfig::override_diagonal_inches`].
pub const DIAGONAL_INCHES: std::ops::RangeInclusive<f32> = 2.0..=60.0;

fn default_fps() -> u8 {
    60
}

/// `network.security`: WPA2 Personal (every network the app creates), or WPA2/WPA3
/// transition (a shared network known to be one).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum SecurityConfig {
    /// WPA2 Personal.
    #[default]
    Wpa2Personal,
    /// WPA2/WPA3 Personal transition mode.
    Wpa3Transition,
}

impl From<SecurityConfig> for carplay_iap2::accessory::WifiSecurity {
    fn from(security: SecurityConfig) -> Self {
        match security {
            SecurityConfig::Wpa2Personal => Self::Wpa2Personal,
            SecurityConfig::Wpa3Transition => Self::Wpa3Transition,
        }
    }
}

/// `inputMode`: see [`InputMode`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum InputModeConfig {
    /// A touchscreen (head units).
    #[default]
    Touch,
    /// A remote or knob first, touch as well (TVs).
    Knob,
    /// Only a knob.
    KnobOnly,
}

impl From<InputModeConfig> for InputMode {
    fn from(mode: InputModeConfig) -> Self {
        match mode {
            InputModeConfig::Touch => Self::Touch,
            InputModeConfig::Knob => Self::Knob,
            InputModeConfig::KnobOnly => Self::KnobOnly,
        }
    }
}

/// `knobLayout`: see [`KnobLayout`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum KnobLayoutConfig {
    /// Left and Right rotate the knob.
    #[default]
    Rotate,
    /// Left and Right tilt it.
    Tilt,
}

impl From<KnobLayoutConfig> for KnobLayout {
    fn from(layout: KnobLayoutConfig) -> Self {
        match layout {
            KnobLayoutConfig::Rotate => Self::Rotate,
            KnobLayoutConfig::Tilt => Self::Tilt,
        }
    }
}

/// `hostApp`.
#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct HostAppConfig {
    /// Show the icon in the CarPlay dock.
    pub enabled: bool,
    /// Label under the icon.
    pub label: String,
    /// Square PNG files of the icon (the app writes 120, 180 and 256 pixel versions).
    #[serde(default)]
    pub icons: Vec<String>,
}

impl Default for HostAppConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            label: "Android".to_owned(),
            icons: Vec::new(),
        }
    }
}

/// The Wi-Fi network the phone is sent to: one the app created, or with `shared` the home
/// network this device is already on (Wi-Fi or Ethernet), whose name and passphrase the user
/// typed.
#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct NetworkConfig {
    /// SSID.
    pub ssid: String,
    /// WPA2 passphrase.
    pub passphrase: String,
    /// Channel number; 0 when unknown (a shared network seen over Ethernet).
    pub channel: u8,
    /// The home network, not one of the app's.
    #[serde(default)]
    pub shared: bool,
    /// How 0x5703 and 0x4301 describe its security.
    #[serde(default)]
    pub security: SecurityConfig,
    /// Interface name (for logs).
    #[serde(default)]
    pub interface: Option<String>,
    /// The receiver's addresses on the network, without scope (`192.168.49.1`, `fe80::...`).
    pub addresses: Vec<IpAddr>,
    /// The access point's MAC address, if Android reveals it.
    #[serde(default)]
    pub mac: Option<String>,
    /// Shared-network mode with the name or the password unknown: ask the iPhone, with
    /// what Android shows and the user set (`ssid` may then be empty and `passphrase` is
    /// unused).
    #[serde(default)]
    pub ask_phone: Option<crate::shared::SharedRequest>,
}

impl Config {
    /// Parses and checks the app's JSON.
    pub fn from_json(json: &str) -> Result<Self> {
        let config: Self = serde_json::from_str(json).context("receiver configuration")?;
        config.validate()?;
        Ok(config)
    }

    /// Checks values the phone would reject.
    pub fn validate(&self) -> Result<()> {
        if self.name.trim().is_empty() || self.name.len() > 63 {
            bail!("the receiver name must be 1 to 63 bytes");
        }
        if !matches!(self.display.fps, 30 | 60) {
            bail!("frame rate {} (expected 30 or 60)", self.display.fps);
        }
        self.display.mode()?;
        if let Some(network) = &self.network {
            let asking = network.shared && network.ask_phone.is_some();
            if !(asking && network.ssid.is_empty())
                && (network.ssid.is_empty() || network.ssid.len() > 32)
            {
                bail!("the Wi-Fi name must be 1 to 32 bytes");
            }
            // A shared network whose password the user skipped goes out with an empty one,
            // and one whose password the iPhone is asked for has none here yet.
            let unknown = network.shared && network.passphrase.is_empty();
            if !unknown
                && let Some(problem) =
                    carplay_iap2::shared_network::passphrase_problem(&network.passphrase)
            {
                bail!("the Wi-Fi passphrase cannot be used: {problem}");
            }
            if network.addresses.is_empty() {
                bail!("the Wi-Fi network has no addresses");
            }
        }
        if self.host_app.enabled && self.host_app.label.trim().is_empty() {
            bail!("the host app label is empty");
        }
        Ok(())
    }

    /// This device's Bluetooth address, if a usable one was given: not all zeros, all ones,
    /// or Android's `02:00:00:00:00:00` stand-in. (Bluetooth addresses have no multicast bit;
    /// the emulator's is `09:00:00:BB:BB:BB`.)
    pub fn bluetooth_mac(&self) -> Option<MacAddress> {
        self.bluetooth_address
            .as_deref()
            .and_then(|a| a.trim().parse::<MacAddress>().ok())
            .filter(|mac| ![[0; 6], [0xFF; 6], [2, 0, 0, 0, 0, 0]].contains(&mac.0))
    }

    /// The AirPlay device ID: the access point's MAC when Android reveals it, else `stored`.
    pub fn device_id(&self, stored: MacAddress) -> MacAddress {
        self.network
            .as_ref()
            .and_then(|n| n.mac.as_deref())
            .and_then(|m| m.trim().parse::<MacAddress>().ok())
            .filter(|mac| usable_mac(*mac))
            .unwrap_or(stored)
    }

    /// The host app as `/info` advertises it, or `None` when disabled.
    pub fn oem_app(&self) -> Result<Option<OemApp>> {
        if !self.host_app.enabled {
            return Ok(None);
        }
        let icons = self
            .host_app
            .icons
            .iter()
            .map(|path| load_icon(Path::new(path)))
            .collect::<Result<Vec<_>>>()?;
        Ok(Some(OemApp {
            visible: true,
            label: self.host_app.label.clone(),
            icons,
        }))
    }

    /// What the receiver advertises; `bluetooth` is the address phones are given.
    pub fn receiver_info(
        &self,
        accessory: &AccessoryIdentity,
        device_id: MacAddress,
        bluetooth: MacAddress,
    ) -> Result<ReceiverInfo> {
        let mode = self.display.mode()?;
        Ok(ReceiverInfo {
            device_id,
            pairing_id: accessory.pairing_id().to_owned(),
            public_key: accessory.public_key().to_bytes(),
            name: self.name.clone(),
            model: self.model.clone().unwrap_or_else(|| "Android".to_owned()),
            manufacturer: self
                .manufacturer
                .clone()
                .unwrap_or_else(|| "carplay-rs".to_owned()),
            source_version: carplay_airplay::info::SOURCE_VERSION.to_owned(),
            firmware_revision: env!("CARGO_PKG_VERSION").to_owned(),
            bluetooth_address: Some(bluetooth),
            display: DisplayInfo {
                uuid: display_uuid(accessory),
                width_pixels: mode.width,
                height_pixels: mode.height,
                width_mm: mode.width_mm,
                height_mm: mode.height_mm,
                max_fps: self.display.fps,
                input: self.input_mode.into(),
            },
            audio_formats: default_audio_formats(),
            night_mode: self.night_mode,
            right_hand_drive: self.right_hand_drive,
            oem_app: self.oem_app()?,
        })
    }
}

/// Not all zeros, not broadcast/multicast, and not Android's `02:00:00:00:00:00` stand-in.
fn usable_mac(mac: MacAddress) -> bool {
    mac.0 != [0; 6] && mac.0 != [2, 0, 0, 0, 0, 0] && mac.0[0] & 1 == 0
}

/// The CarPlay screen: pixels the phone renders and the physical size it designs for.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DisplayMode {
    /// Width in pixels.
    pub width: u16,
    /// Height in pixels.
    pub height: u16,
    /// Width in millimetres.
    pub width_mm: u16,
    /// Height in millimetres.
    pub height_mm: u16,
}

impl DisplayConfig {
    /// The CarPlay screen for this window: landscape, at most [`AUTO_MAX`] with the window's
    /// aspect ratio, and the physical size of the part of the window it fills. An override
    /// replaces the pixel size (letterboxed into the window) or the physical size.
    pub fn mode(&self) -> Result<DisplayMode> {
        if self.width_pixels == 0 || self.height_pixels == 0 {
            bail!("the window size is unknown");
        }
        // CarPlay is landscape; the CarPlay screen turns the device sideways.
        let (window_w, window_h, dpi_w, dpi_h) = if self.height_pixels > self.width_pixels {
            (self.height_pixels, self.width_pixels, self.ydpi, self.xdpi)
        } else {
            (self.width_pixels, self.height_pixels, self.xdpi, self.ydpi)
        };
        let (width, height) = match (self.override_width, self.override_height) {
            (Some(w), Some(h)) => {
                if !(MIN_WIDTH..=MAX_WIDTH).contains(&w) || !(MIN_HEIGHT..=MAX_HEIGHT).contains(&h)
                {
                    bail!(
                        "screen size {w}x{h} is outside {MIN_WIDTH}x{MIN_HEIGHT} to {MAX_WIDTH}x{MAX_HEIGHT}"
                    );
                }
                (w, h)
            }
            (None, None) => auto_size(window_w, window_h),
            _ => bail!("set both the width and the height, or neither"),
        };
        // The part of the window the picture fills, in window pixels.
        let scale =
            (f64::from(window_w) / f64::from(width)).min(f64::from(window_h) / f64::from(height));
        let fill_w = f64::from(width) * scale;
        let fill_h = f64::from(height) * scale;
        // A given diagonal replaces the reported density on both axes.
        let (dpi_w, dpi_h) = match self.override_diagonal_inches {
            Some(inches) => {
                if !DIAGONAL_INCHES.contains(&inches) {
                    bail!(
                        "a diagonal of {inches} inches is outside {} to {}",
                        DIAGONAL_INCHES.start(),
                        DIAGONAL_INCHES.end()
                    );
                }
                #[allow(clippy::cast_possible_truncation)]
                let dpi =
                    (f64::from(window_w).hypot(f64::from(window_h)) / f64::from(inches)) as f32;
                (dpi, dpi)
            }
            None => (dpi_w, dpi_h),
        };
        let mm = |pixels: f64, dpi: f32| -> u16 {
            let dpi = if dpi.is_finite() && dpi > 20.0 {
                f64::from(dpi)
            } else {
                160.0
            };
            to_u16((pixels / dpi * 25.4).round()).max(1)
        };
        let width_mm = match self.override_width_mm {
            Some(v) => u16::try_from(v).context("width in mm")?,
            None => mm(fill_w, dpi_w),
        };
        let height_mm = match self.override_height_mm {
            Some(v) => u16::try_from(v).context("height in mm")?,
            None => mm(fill_h, dpi_h),
        };
        if width_mm == 0 || height_mm == 0 {
            bail!("the physical size must not be zero");
        }
        Ok(DisplayMode {
            width: u16::try_from(width).context("width")?,
            height: u16::try_from(height).context("height")?,
            width_mm,
            height_mm,
        })
    }
}

/// The window's aspect ratio within [`AUTO_MAX`], in even pixel counts, at least the minimum.
fn auto_size(window_w: u32, window_h: u32) -> (u32, u32) {
    let (max_w, max_h) = AUTO_MAX;
    let scale = (f64::from(max_w) / f64::from(window_w))
        .min(f64::from(max_h) / f64::from(window_h))
        .min(1.0);
    let even = |v: f64| -> u32 { (to_u32(v.round()) / 2) * 2 };
    (
        even(f64::from(window_w) * scale).clamp(MIN_WIDTH, max_w),
        even(f64::from(window_h) * scale).clamp(MIN_HEIGHT, max_h),
    )
}

#[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
fn to_u16(value: f64) -> u16 {
    // Saturating; NaN becomes 0.
    value as u16
}

#[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
fn to_u32(value: f64) -> u32 {
    value as u32
}

fn load_icon(path: &Path) -> Result<OemIcon> {
    let context = || format!("host app icon {}", path.display());
    let size = std::fs::metadata(path).with_context(context)?.len();
    if size > MAX_ICON_BYTES {
        bail!("{}: {size} bytes is over the 1 MiB limit", context());
    }
    let png = std::fs::read(path).with_context(context)?;
    let (width, height) =
        png_size(&png).with_context(|| format!("{}: not a PNG file", context()))?;
    if width == 0 || height == 0 || width > MAX_ICON_PIXELS || height > MAX_ICON_PIXELS {
        bail!(
            "{}: {width}x{height} is outside 1 to {MAX_ICON_PIXELS} pixels per side",
            context()
        );
    }
    Ok(OemIcon {
        png,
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

/// A stable display UUID derived from the pairing identity, so the phone sees the same
/// screen across restarts (as the Linux receiver does).
pub fn display_uuid(accessory: &AccessoryIdentity) -> String {
    let key = accessory.public_key().to_bytes();
    let mut b = [0u8; 16];
    b.copy_from_slice(&key[..16]);
    b[6] = (b[6] & 0x0F) | 0x40;
    b[8] = (b[8] & 0x3F) | 0x80;
    let h = b.iter().fold(String::new(), |mut out, x| {
        let _ = write!(out, "{x:02x}");
        out
    });
    format!(
        "{}-{}-{}-{}-{}",
        &h[0..8],
        &h[8..12],
        &h[12..16],
        &h[16..20],
        &h[20..32]
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn display(w: u32, h: u32, dpi: f32) -> DisplayConfig {
        DisplayConfig {
            width_pixels: w,
            height_pixels: h,
            xdpi: dpi,
            ydpi: dpi,
            fps: 60,
            ..DisplayConfig::default()
        }
    }

    #[test]
    fn small_landscape_window_is_used_as_is() {
        // A 7-inch 1024x600 head unit at 170 dpi.
        let mode = display(1024, 600, 170.0).mode().unwrap();
        assert_eq!((mode.width, mode.height), (1024, 600));
        assert_eq!((mode.width_mm, mode.height_mm), (153, 90));
    }

    #[test]
    fn portrait_phone_turns_sideways_and_scales_down() {
        // 1080x2400 phone at 400 dpi: landscape 2400x1080, scaled to 1920 wide.
        let mode = display(1080, 2400, 400.0).mode().unwrap();
        assert_eq!((mode.width, mode.height), (1920, 864));
        // The picture fills the whole screen: 2400 px / 400 dpi = 6 in = 152.4 mm.
        assert_eq!((mode.width_mm, mode.height_mm), (152, 69));
    }

    #[test]
    fn tablet_is_capped_by_height() {
        let mode = display(2560, 1600, 320.0).mode().unwrap();
        assert_eq!((mode.width, mode.height), (1728, 1080));
    }

    #[test]
    fn override_is_letterboxed_into_the_window() {
        let mut config = display(2400, 1080, 400.0);
        config.override_width = Some(800);
        config.override_height = Some(480);
        let mode = config.mode().unwrap();
        assert_eq!((mode.width, mode.height), (800, 480));
        // 800x480 scaled to the 1080 height is 1800x1080 window pixels: 114 x 69 mm.
        assert_eq!((mode.width_mm, mode.height_mm), (114, 69));
        config.override_width_mm = Some(200);
        config.override_height_mm = Some(120);
        assert_eq!(config.mode().unwrap().width_mm, 200);
        config.override_height = None;
        assert!(config.mode().is_err());
        config.override_height = Some(100);
        assert!(config.mode().is_err());
    }

    #[test]
    fn head_unit_screens() {
        // (window, reported dpi) -> (CarPlay pixels, mm): common aftermarket head units.
        let cases = [
            ((1024, 600), 160.0, (1024, 600), (163, 95)),
            ((1280, 720), 160.0, (1280, 720), (203, 114)),
            ((1280, 480), 160.0, (1280, 480), (203, 76)),
            ((1920, 720), 240.0, (1920, 720), (203, 76)),
            // Taller than 1080: scaled to 1080 high, the picture still fills the screen.
            ((2000, 1200), 240.0, (1800, 1080), (212, 127)),
        ];
        for ((w, h), dpi, pixels, mm) in cases {
            let mode = display(w, h, dpi).mode().unwrap();
            assert_eq!((mode.width, mode.height), pixels, "{w}x{h}");
            assert_eq!((mode.width_mm, mode.height_mm), mm, "{w}x{h}");
        }
    }

    #[test]
    fn diagonal_replaces_a_wrong_density() {
        // A 10.1-inch 1024x600 unit that claims 240 dpi would be reported as 108 x 64 mm.
        let mut config = display(1024, 600, 240.0);
        assert_eq!(config.mode().unwrap().width_mm, 108);
        config.override_diagonal_inches = Some(10.1);
        let mode = config.mode().unwrap();
        assert_eq!((mode.width, mode.height), (1024, 600));
        // 10.1 in over hypot(1024, 600) = 1186.8 px: 117.5 dpi, 1024 px = 221 mm, 600 px = 130 mm.
        assert_eq!((mode.width_mm, mode.height_mm), (221, 130));
        // Millimetres given directly win.
        config.override_width_mm = Some(200);
        config.override_height_mm = Some(117);
        assert_eq!(config.mode().unwrap().width_mm, 200);
        config.override_diagonal_inches = Some(0.5);
        assert!(config.mode().is_err());
    }

    #[test]
    fn unknown_density_falls_back_to_160_dpi() {
        let mode = display(800, 480, 0.0).mode().unwrap();
        assert_eq!((mode.width_mm, mode.height_mm), (127, 76));
    }

    #[test]
    fn parses_the_app_json() {
        let json = r#"{
            "name": "Car",
            "display": {"widthPixels": 1280, "heightPixels": 720, "xdpi": 160, "ydpi": 160, "fps": 30},
            "nightMode": true,
            "hostApp": {"enabled": true, "label": "Phone", "icons": []},
            "network": {"ssid": "DIRECT-ab-Car", "passphrase": "12345678", "channel": 149,
                        "interface": "p2p-wlan0-0",
                        "addresses": ["192.168.49.1", "fe80::1"], "mac": "02:00:00:00:00:00"},
            "bluetoothAddress": "aa:bb:cc:dd:ee:ff"
        }"#;
        let config = Config::from_json(json).unwrap();
        assert_eq!(config.port, CONTROL_PORT);
        assert!(config.microphone);
        assert_eq!(config.display.fps, 30);
        assert_eq!(
            config.bluetooth_mac(),
            Some("AA:BB:CC:DD:EE:FF".parse().unwrap())
        );
        // Android's stand-in MAC is not used as the device ID.
        let stored: MacAddress = "06:11:22:33:44:55".parse().unwrap();
        assert_eq!(config.device_id(stored), stored);
        let accessory = AccessoryIdentity::new("X", [3; 32]);
        let bluetooth = config.bluetooth_mac().unwrap();
        let info = config.receiver_info(&accessory, stored, bluetooth).unwrap();
        assert_eq!(info.bluetooth_address, Some(bluetooth));
        assert_eq!(info.display.width_pixels, 1280);
        assert_eq!(info.display.input, InputMode::Touch);
        assert!(info.night_mode);
        assert_eq!(info.oem_app.unwrap().label, "Phone");
        assert_eq!(config.knob_layout, KnobLayoutConfig::Rotate);
        assert!(!config.network.as_ref().unwrap().shared);

        let tv = Config::from_json(&json.replace(
            "\"nightMode\": true,",
            "\"nightMode\": true, \"inputMode\": \"knob\", \"knobLayout\": \"tilt\",",
        ))
        .unwrap();
        let info = tv.receiver_info(&accessory, stored, bluetooth).unwrap();
        assert_eq!(info.display.input, InputMode::Knob);
        assert_eq!(KnobLayout::from(tv.knob_layout), KnobLayout::Tilt);
        let shared = Config::from_json(
            &json.replace("\"channel\": 149,", "\"channel\": 0, \"shared\": true,"),
        )
        .unwrap();
        assert!(shared.network.unwrap().shared);
        // A shared network may go out without its password (Skip); a network of the app's own
        // may not.
        let skipped = json
            .replace("\"channel\": 149,", "\"channel\": 0, \"shared\": true,")
            .replace("\"12345678\"", "\"\"");
        assert!(Config::from_json(&skipped).is_ok());
        // Asking the iPhone: the name may be unknown.
        let asking = skipped.replace(
            "\"shared\": true,",
            "\"shared\": true, \"askPhone\": {\"transport\": \"Ethernet\"},",
        );
        let asking = asking.replace("\"ssid\": \"DIRECT-ab-Car\"", "\"ssid\": \"\"");
        let config = Config::from_json(&asking).unwrap();
        assert!(config.network.unwrap().ask_phone.is_some());
        assert!(
            Config::from_json(&skipped.replace("\"ssid\": \"DIRECT-ab-Car\"", "\"ssid\": \"\""))
                .is_err()
        );
        assert!(Config::from_json(&json.replace("\"12345678\"", "\"\"")).is_err());
        assert!(
            Config::from_json(&json.replace("\"nightMode\": true,", "\"inputMode\": \"mouse\","))
                .is_err()
        );

        for (given, usable) in [
            ("09:00:00:bb:bb:bb", true),
            ("02:00:00:00:00:00", false),
            ("00:00:00:00:00:00", false),
            ("FF:FF:FF:FF:FF:FF", false),
            ("not an address", false),
        ] {
            let config = Config::from_json(&json.replace("aa:bb:cc:dd:ee:ff", given)).unwrap();
            assert_eq!(config.bluetooth_mac().is_some(), usable, "{given}");
        }

        assert!(Config::from_json(&json.replace("12345678", "short")).is_err());
        assert!(Config::from_json(&json.replace("\"fps\": 30", "\"fps\": 25")).is_err());
        assert!(Config::from_json(&json.replace("\"name\"", "\"nmae\"")).is_err());
    }

    #[test]
    fn icons_are_checked() {
        let dir = std::env::temp_dir().join(format!(
            "carplay-android-icon-{}",
            crate::state::random_uuid()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let good = dir.join("icon.png");
        let mut png = b"\x89PNG\r\n\x1a\n\0\0\0\rIHDR".to_vec();
        png.extend_from_slice(&120u32.to_be_bytes());
        png.extend_from_slice(&120u32.to_be_bytes());
        std::fs::write(&good, &png).unwrap();
        let bad = dir.join("icon.jpg");
        std::fs::write(&bad, b"\xFF\xD8\xFF").unwrap();
        let icon = load_icon(&good).unwrap();
        assert_eq!((icon.width, icon.height), (120, 120));
        assert!(load_icon(&bad).is_err());
        assert!(load_icon(&dir.join("missing.png")).is_err());
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn display_uuid_is_stable_v4() {
        let identity = AccessoryIdentity::new("X", [3; 32]);
        let a = display_uuid(&identity);
        assert_eq!(a, display_uuid(&identity));
        assert_eq!(a.len(), 36);
        assert_eq!(&a[14..15], "4");
    }
}
