//! What the receiver tells the iPhone about itself: the `/info` dictionary and the
//! `_airplay._tcp` TXT record. Both are built from one [`ReceiverInfo`] so the values that
//! must agree (device ID, features, pairing identity) always do.

use plist::{Dictionary, Value};

use crate::hid;

/// AirPlay feature bits this receiver advertises: screen (7), rotate (8), audio (9),
/// PCM (18), AAC-LC (20), unencrypted audio (22), MFi-SAP (26), unified Bonjour (30),
/// car (32), CarPlay control (37), HomeKit pairing and encryption (38).
pub const FEATURES: u64 = (1 << 7)
    | (1 << 8)
    | (1 << 9)
    | (1 << 18)
    | (1 << 20)
    | (1 << 22)
    | (1 << 26)
    | (1 << 30)
    | (1 << 32)
    | (1 << 37)
    | (1 << 38);

/// Status flags: "audio cable attached".
pub const STATUS_FLAGS: u32 = 0x4;

/// Stream types.
pub mod stream_type {
    /// Main audio (telephony, Siri, alerts, default).
    pub const MAIN_AUDIO: i64 = 100;
    /// Alternate audio (navigation prompts mixed over main audio).
    pub const ALT_AUDIO: i64 = 101;
    /// Main high-quality audio (media).
    pub const MAIN_HIGH_AUDIO: i64 = 102;
    /// Main screen.
    pub const MAIN_SCREEN: i64 = 110;
    /// Alternate screen (instrument cluster).
    pub const ALT_SCREEN: i64 = 111;
    /// Generic data stream (iAP2 tunnel).
    pub const DATA: i64 = 130;
}

/// `audioFormat` bits.
pub mod audio_format {
    /// PCM 8 kHz 16-bit mono.
    pub const PCM_8K_MONO: u64 = 1 << 2;
    /// PCM 16 kHz 16-bit mono.
    pub const PCM_16K_MONO: u64 = 1 << 4;
    /// PCM 24 kHz 16-bit mono.
    pub const PCM_24K_MONO: u64 = 1 << 6;
    /// PCM 48 kHz 16-bit stereo.
    pub const PCM_48K_STEREO: u64 = 1 << 15;
    /// AAC-LC 44.1 kHz stereo.
    pub const AAC_LC_44K_STEREO: u64 = 1 << 22;
    /// AAC-LC 48 kHz stereo.
    pub const AAC_LC_48K_STEREO: u64 = 1 << 23;
    /// AAC-ELD 44.1 kHz stereo.
    pub const AAC_ELD_44K_STEREO: u64 = 1 << 24;
    /// AAC-ELD 48 kHz stereo.
    pub const AAC_ELD_48K_STEREO: u64 = 1 << 25;
    /// AAC-ELD 16 kHz mono.
    pub const AAC_ELD_16K_MONO: u64 = 1 << 26;
    /// AAC-ELD 24 kHz mono.
    pub const AAC_ELD_24K_MONO: u64 = 1 << 27;
    /// Opus 16 kHz mono.
    pub const OPUS_16K_MONO: u64 = 1 << 28;
    /// Opus 24 kHz mono.
    pub const OPUS_24K_MONO: u64 = 1 << 29;
    /// Opus 48 kHz mono.
    pub const OPUS_48K_MONO: u64 = 1 << 30;

    /// PCM 8, 16, 24, 32 and 48 kHz, mono and stereo, 16-bit (bits 2–9, 14–15): what the
    /// voice and alert rows offer for playback.
    pub const PCM_VOICE_OUT: u64 = 0xC3FC;
    /// PCM 8, 16, 24, 32 and 48 kHz mono, 16-bit (bits 2, 4, 6, 8, 14): what the rows with a
    /// microphone offer for capture.
    pub const PCM_MONO_IN: u64 = 0x4154;
    /// Every Opus format.
    pub const OPUS_ALL: u64 = OPUS_16K_MONO | OPUS_24K_MONO | OPUS_48K_MONO;
}

/// A colon-separated MAC address such as `AA:BB:CC:DD:EE:FF`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub struct MacAddress(pub [u8; 6]);

impl MacAddress {
    /// The 48-bit address as an integer, as used by the `AirPlay-Receiver-Device-ID` header.
    pub fn as_u64(self) -> u64 {
        self.0
            .iter()
            .fold(0u64, |acc, &b| (acc << 8) | u64::from(b))
    }
}

impl std::fmt::Display for MacAddress {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        for (index, byte) in self.0.iter().enumerate() {
            if index > 0 {
                f.write_str(":")?;
            }
            write!(f, "{byte:02X}")?;
        }
        Ok(())
    }
}

impl std::str::FromStr for MacAddress {
    type Err = InvalidMacAddress;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        let mut out = [0u8; 6];
        let mut parts = s.split([':', '-']);
        for byte in &mut out {
            let part = parts.next().ok_or(InvalidMacAddress)?;
            if part.len() != 2 {
                return Err(InvalidMacAddress);
            }
            *byte = u8::from_str_radix(part, 16).map_err(|_| InvalidMacAddress)?;
        }
        if parts.next().is_some() {
            return Err(InvalidMacAddress);
        }
        Ok(Self(out))
    }
}

/// A string is not a MAC address.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[error("not a MAC address (expected AA:BB:CC:DD:EE:FF)")]
pub struct InvalidMacAddress;

/// The head unit's display.
#[derive(Debug, Clone, PartialEq)]
pub struct DisplayInfo {
    /// Display UUID; screen SETUP and HID devices refer to it.
    pub uuid: String,
    /// Encoded video width in pixels.
    pub width_pixels: u16,
    /// Encoded video height in pixels.
    pub height_pixels: u16,
    /// Physical width in millimetres (its ratio to the height sets the UI aspect).
    pub width_mm: u16,
    /// Physical height in millimetres.
    pub height_mm: u16,
    /// Maximum frame rate (30 or 60).
    pub max_fps: u8,
    /// How the user drives CarPlay on this display.
    pub input: InputMode,
}

/// How the user drives CarPlay: what `/info` declares as the display's `features` and
/// `primaryInputDevice`. The touchscreen and knob HID
/// devices are declared either way.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum InputMode {
    /// A touchscreen, with a knob as well (features: knob + high-fidelity touch).
    #[default]
    Touch,
    /// A knob first, touch as well: a remote control or rotary controller that the phone
    /// should give a focus highlight to.
    Knob,
    /// Only a knob (features: knob); iOS then offers its linear keyboard.
    KnobOnly,
}

impl InputMode {
    /// Display `features`: 0x02 knob, 0x08 high-fidelity touch.
    pub fn features(self) -> u8 {
        match self {
            Self::Touch | Self::Knob => 0x0A,
            Self::KnobOnly => 0x02,
        }
    }

    /// Display `primaryInputDevice`: 1 touchscreen, 3 knob.
    pub fn primary_input_device(self) -> u8 {
        match self {
            Self::Touch => 1,
            Self::Knob | Self::KnobOnly => 3,
        }
    }
}

/// One row of the advertised audio capability table.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AudioFormatEntry {
    /// Stream type (100, 101 or 102).
    pub stream_type: i64,
    /// Audio type, e.g. `default`, `media`, `telephony`.
    pub audio_type: &'static str,
    /// Formats the receiver can send (microphone), as `audioFormat` bits.
    pub input_formats: u64,
    /// Formats the receiver can play, as `audioFormat` bits.
    pub output_formats: u64,
}

/// The audio table this receiver advertises, at 48 kHz. Over Wi-Fi the phone wants
/// compressed audio: AAC-LC for music (102) and Opus for everything else, in
/// both directions on rows with a microphone. PCM-only voice rows get no audio at all, music
/// included. PCM stays offered for wired use.
pub fn default_audio_formats() -> Vec<AudioFormatEntry> {
    use audio_format::{AAC_LC_48K_STEREO, OPUS_ALL, PCM_48K_STEREO, PCM_MONO_IN, PCM_VOICE_OUT};
    let row = |stream_type, audio_type, input_formats, output_formats| AudioFormatEntry {
        stream_type,
        audio_type,
        input_formats,
        output_formats,
    };
    let voice = OPUS_ALL | PCM_MONO_IN;
    vec![
        row(
            stream_type::MAIN_AUDIO,
            "compatibility",
            PCM_MONO_IN,
            PCM_VOICE_OUT,
        ),
        row(stream_type::ALT_AUDIO, "compatibility", 0, PCM_VOICE_OUT),
        row(
            stream_type::MAIN_AUDIO,
            "default",
            voice,
            OPUS_ALL | PCM_VOICE_OUT,
        ),
        row(
            stream_type::MAIN_AUDIO,
            "alert",
            0,
            OPUS_ALL | PCM_VOICE_OUT,
        ),
        row(stream_type::MAIN_AUDIO, "media", 0, PCM_48K_STEREO),
        row(stream_type::MAIN_AUDIO, "telephony", voice, voice),
        row(stream_type::MAIN_AUDIO, "speechRecognition", voice, voice),
        row(
            stream_type::ALT_AUDIO,
            "default",
            0,
            OPUS_ALL | PCM_VOICE_OUT,
        ),
        row(stream_type::MAIN_HIGH_AUDIO, "media", 0, AAC_LC_48K_STEREO),
    ]
}

/// `audioLatencies` selectors, as (stream type, audio type); every entry declares 0 µs both
/// ways.
pub const AUDIO_LATENCY_SELECTORS: &[(i64, Option<&str>)] = &[
    (stream_type::MAIN_AUDIO, None),
    (stream_type::MAIN_AUDIO, Some("default")),
    (stream_type::MAIN_AUDIO, Some("media")),
    (stream_type::MAIN_AUDIO, Some("telephony")),
    (stream_type::MAIN_AUDIO, Some("speechRecognition")),
    (stream_type::MAIN_AUDIO, Some("alert")),
    (stream_type::ALT_AUDIO, None),
    (stream_type::ALT_AUDIO, Some("default")),
    (stream_type::MAIN_HIGH_AUDIO, Some("default")),
];

/// One image of the host ("OEM") app icon.
#[derive(Clone, PartialEq, Eq)]
pub struct OemIcon {
    /// PNG data.
    pub png: Vec<u8>,
    /// Width in pixels.
    pub width: u16,
    /// Height in pixels.
    pub height: u16,
    /// `true` if the image is final; `false` lets the phone apply its own icon styling.
    pub prerendered: bool,
}

impl std::fmt::Debug for OemIcon {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("OemIcon")
            .field("png_bytes", &self.png.len())
            .field("width", &self.width)
            .field("height", &self.height)
            .field("prerendered", &self.prerendered)
            .finish()
    }
}

/// The head unit's own app, shown in the CarPlay dock. Tapping it makes the phone send
/// `requestUI` ([`crate::session::SessionEvent::RequestUi`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OemApp {
    /// Show the icon.
    pub visible: bool,
    /// Label under the icon.
    pub label: String,
    /// The icon at one or more sizes (120, 180 and 256 pixels square are typical).
    pub icons: Vec<OemIcon>,
}

/// Everything the receiver advertises about itself.
#[derive(Debug, Clone)]
pub struct ReceiverInfo {
    /// AirPlay device ID (the Wi-Fi interface MAC). TXT `deviceid` and `/info deviceID`.
    pub device_id: MacAddress,
    /// Pairing identifier (TXT `pi`, pairing `Identifier`), a UUID string.
    pub pairing_id: String,
    /// Long-term Ed25519 public key (TXT `pk`).
    pub public_key: [u8; 32],
    /// Name shown on the phone.
    pub name: String,
    /// Model string.
    pub model: String,
    /// Manufacturer string.
    pub manufacturer: String,
    /// AirPlay source version (TXT `srcvers`).
    pub source_version: String,
    /// Firmware revision string.
    pub firmware_revision: String,
    /// The head unit's Bluetooth address, if any.
    pub bluetooth_address: Option<MacAddress>,
    /// The display.
    pub display: DisplayInfo,
    /// Audio capability table.
    pub audio_formats: Vec<AudioFormatEntry>,
    /// Start in night (dark) mode.
    pub night_mode: bool,
    /// Right-hand-drive vehicle.
    pub right_hand_drive: bool,
    /// The head unit's own app in the CarPlay dock; `None` leaves the keys out of `/info`.
    pub oem_app: Option<OemApp>,
}

/// AirPlay source version we advertise (a version known to work with current iOS).
pub const SOURCE_VERSION: &str = "320.20";

impl ReceiverInfo {
    /// `features` as it appears in TXT: `0x<low32>,0x<high32>`.
    pub fn features_txt() -> String {
        format!("0x{:X},0x{:X}", FEATURES & 0xFFFF_FFFF, FEATURES >> 32)
    }

    /// The `_airplay._tcp` TXT record, in a fixed order.
    pub fn txt_record(&self) -> Vec<(String, String)> {
        vec![
            ("deviceid".into(), self.device_id.to_string()),
            ("features".into(), Self::features_txt()),
            ("flags".into(), format!("0x{STATUS_FLAGS:X}")),
            ("model".into(), self.model.clone()),
            ("pi".into(), self.pairing_id.clone()),
            ("pk".into(), hex_lower(&self.public_key)),
            ("protovers".into(), "1.1".into()),
            ("srcvers".into(), self.source_version.clone()),
        ]
    }

    /// The TXT record in DNS wire form (`[len]["key=value"]…`), as `/info` returns it when the
    /// phone asks only for `txtAirPlay`.
    pub fn txt_wire(&self) -> Vec<u8> {
        let mut out = Vec::new();
        for (key, value) in self.txt_record() {
            let entry = format!("{key}={value}");
            let bytes = &entry.as_bytes()[..entry.len().min(255)];
            out.push(u8::try_from(bytes.len()).unwrap_or(u8::MAX));
            out.extend_from_slice(bytes);
        }
        out
    }

    /// The full `/info` dictionary.
    pub fn info_dictionary(&self) -> Dictionary {
        let mut dict = Dictionary::new();
        dict.insert("deviceID".into(), self.device_id.to_string().into());
        dict.insert("features".into(), int_u64(FEATURES));
        dict.insert("statusFlags".into(), Value::Integer(STATUS_FLAGS.into()));
        dict.insert("name".into(), self.name.clone().into());
        dict.insert("model".into(), self.model.clone().into());
        dict.insert("manufacturer".into(), self.manufacturer.clone().into());
        dict.insert("sourceVersion".into(), self.source_version.clone().into());
        dict.insert(
            "firmwareRevision".into(),
            self.firmware_revision.clone().into(),
        );
        dict.insert("hardwareRevision".into(), "1.0".into());
        dict.insert("protocolVersion".into(), "1.1".into());
        dict.insert("pi".into(), self.pairing_id.clone().into());
        dict.insert("pk".into(), Value::Data(self.public_key.to_vec()));
        if let Some(bt) = self.bluetooth_address {
            dict.insert(
                "bluetoothIDs".into(),
                Value::Array(vec![bt.to_string().into()]),
            );
        }
        dict.insert("nightMode".into(), self.night_mode.into());
        dict.insert("rightHandDrive".into(), self.right_hand_drive.into());
        dict.insert("limitedUI".into(), false.into());
        dict.insert("keepAliveLowPower".into(), true.into());
        dict.insert("keepAliveSendStatsAsBody".into(), false.into());
        dict.insert(
            "extendedFeatures".into(),
            Value::Array(vec!["vocoderInfo".into(), "enhancedRequestCarUI".into()]),
        );
        dict.insert("displays".into(), Value::Array(vec![self.display_entry()]));
        dict.insert("hidDevices".into(), Value::Array(self.hid_devices()));
        dict.insert(
            "audioFormats".into(),
            Value::Array(
                self.audio_formats
                    .iter()
                    .map(|entry| {
                        let mut d = Dictionary::new();
                        d.insert("type".into(), Value::Integer(entry.stream_type.into()));
                        d.insert("audioType".into(), entry.audio_type.into());
                        if entry.input_formats != 0 {
                            d.insert("audioInputFormats".into(), int_u64(entry.input_formats));
                        }
                        d.insert("audioOutputFormats".into(), int_u64(entry.output_formats));
                        Value::Dictionary(d)
                    })
                    .collect(),
            ),
        );
        dict.insert(
            "audioLatencies".into(),
            Value::Array(
                AUDIO_LATENCY_SELECTORS
                    .iter()
                    .map(|&(stream_type, audio_type)| {
                        let mut d = Dictionary::new();
                        d.insert("type".into(), Value::Integer(stream_type.into()));
                        if let Some(audio_type) = audio_type {
                            d.insert("audioType".into(), audio_type.into());
                        }
                        d.insert("inputLatencyMicros".into(), Value::Integer(0.into()));
                        d.insert("outputLatencyMicros".into(), Value::Integer(0.into()));
                        Value::Dictionary(d)
                    })
                    .collect(),
            ),
        );
        dict.insert("modes".into(), Value::Dictionary(initial_modes()));
        if let Some(app) = &self.oem_app {
            dict.insert("oemIconVisible".into(), app.visible.into());
            dict.insert("oemIconLabel".into(), app.label.clone().into());
            let icons = app
                .icons
                .iter()
                .map(|icon| {
                    let mut d = Dictionary::new();
                    d.insert("imageData".into(), Value::Data(icon.png.clone()));
                    d.insert("widthPixels".into(), Value::Integer(icon.width.into()));
                    d.insert("heightPixels".into(), Value::Integer(icon.height.into()));
                    d.insert("prerendered".into(), icon.prerendered.into());
                    Value::Dictionary(d)
                })
                .collect();
            dict.insert("oemIcons".into(), Value::Array(icons));
            // Older phones read a single image.
            if let Some(largest) = app.icons.iter().max_by_key(|icon| icon.width) {
                dict.insert("oemIcon".into(), Value::Data(largest.png.clone()));
            }
        }
        dict
    }

    fn display_entry(&self) -> Value {
        let display = &self.display;
        let mut view = Dictionary::new();
        view.insert("originXPixels".into(), Value::Integer(0.into()));
        view.insert("originYPixels".into(), Value::Integer(0.into()));
        view.insert(
            "widthPixels".into(),
            Value::Integer(display.width_pixels.into()),
        );
        view.insert(
            "heightPixels".into(),
            Value::Integer(display.height_pixels.into()),
        );
        let mut safe = view.clone();
        safe.insert("drawUIOutsideSafeArea".into(), false.into());
        view.insert("safeArea".into(), Value::Dictionary(safe));

        let mut d = Dictionary::new();
        d.insert("uuid".into(), display.uuid.clone().into());
        d.insert(
            "type".into(),
            Value::Integer(stream_type::MAIN_SCREEN.into()),
        );
        d.insert(
            "widthPixels".into(),
            Value::Integer(display.width_pixels.into()),
        );
        d.insert(
            "heightPixels".into(),
            Value::Integer(display.height_pixels.into()),
        );
        d.insert(
            "widthPhysical".into(),
            Value::Integer(display.width_mm.into()),
        );
        d.insert(
            "heightPhysical".into(),
            Value::Integer(display.height_mm.into()),
        );
        d.insert("maxFPS".into(), Value::Integer(display.max_fps.into()));
        d.insert(
            "features".into(),
            Value::Integer(display.input.features().into()),
        );
        d.insert(
            "primaryInputDevice".into(),
            Value::Integer(display.input.primary_input_device().into()),
        );
        d.insert(
            "viewAreas".into(),
            Value::Array(vec![Value::Dictionary(view)]),
        );
        d.insert("initialViewArea".into(), Value::Integer(0.into()));
        d.insert("viewAreaTransitionControl".into(), false.into());
        for key in [
            "uiAppearanceMode",
            "uiAppearanceSetting",
            "mapAppearanceMode",
            "mapAppearanceSetting",
        ] {
            d.insert(key.into(), Value::Integer(0.into()));
        }
        Value::Dictionary(d)
    }

    fn hid_devices(&self) -> Vec<Value> {
        let display = &self.display;
        let device = |uuid: &str, name: &str, descriptor: Vec<u8>| {
            let mut d = Dictionary::new();
            d.insert("uuid".into(), uuid.into());
            d.insert("name".into(), name.into());
            d.insert("displayUUID".into(), display.uuid.clone().into());
            d.insert("hidDescriptor".into(), Value::Data(descriptor));
            d.insert("hidVendorID".into(), Value::Integer(hid::VENDOR_ID.into()));
            d.insert(
                "hidProductID".into(),
                Value::Integer(hid::PRODUCT_ID.into()),
            );
            d.insert("hidCountryCode".into(), Value::Integer(0.into()));
            Value::Dictionary(d)
        };
        vec![
            device(
                hid::uuid::TOUCHSCREEN,
                "Touch Screen",
                hid::touchscreen_descriptor(display.width_pixels, display.height_pixels),
            ),
            device(hid::uuid::KNOB, "Knob", hid::knob_descriptor()),
            device(
                hid::uuid::MEDIA_BUTTONS,
                "Media Buttons",
                hid::media_buttons_descriptor(),
            ),
        ]
    }
}

/// Initial resource ownership: everything belongs to the phone.
pub fn initial_modes() -> Dictionary {
    let resource = |id: i64| {
        let mut d = Dictionary::new();
        d.insert("resourceID".into(), Value::Integer(id.into()));
        d.insert("transferType".into(), Value::Integer(1.into())); // take
        d.insert("transferPriority".into(), Value::Integer(100.into())); // niceToHave
        d.insert("takeConstraint".into(), Value::Integer(100.into())); // anytime
        d.insert("borrowConstraint".into(), Value::Integer(100.into()));
        d.insert("unborrowConstraint".into(), Value::Integer(100.into()));
        Value::Dictionary(d)
    };
    let app_state = |id: i64, key: &str, value: Value| {
        let mut d = Dictionary::new();
        d.insert("appStateID".into(), Value::Integer(id.into()));
        d.insert(key.into(), value);
        Value::Dictionary(d)
    };
    let mut modes = Dictionary::new();
    modes.insert(
        "resources".into(),
        Value::Array(vec![resource(1), resource(2)]),
    );
    modes.insert(
        "appStates".into(),
        Value::Array(vec![
            app_state(2, "state", false.into()),
            app_state(3, "state", false.into()),
            app_state(1, "speechMode", Value::Integer((-1i64).into())),
        ]),
    );
    modes
}

/// `changeModes` parameters for the head unit taking the main screen for its own UI (the
/// user opened the host app): user-initiated; the phone may take the screen back only when
/// the user asks, and may borrow it (an incoming call, Siri) at any time.
pub fn take_screen_modes() -> Dictionary {
    let mut screen = Dictionary::new();
    screen.insert("resourceID".into(), Value::Integer(1.into()));
    screen.insert("transferType".into(), Value::Integer(1.into())); // take
    screen.insert("transferPriority".into(), Value::Integer(500.into())); // userInitiated
    screen.insert("takeConstraint".into(), Value::Integer(500.into())); // userInitiated
    screen.insert("borrowConstraint".into(), Value::Integer(100.into())); // anytime
    screen.insert("unborrowConstraint".into(), Value::Integer(100.into()));
    let mut modes = Dictionary::new();
    modes.insert(
        "resources".into(),
        Value::Array(vec![Value::Dictionary(screen)]),
    );
    modes.insert("reasonStr".into(), "host app opened".into());
    modes
}

/// `changeModes` parameters giving the main screen back to the phone.
pub fn untake_screen_modes() -> Dictionary {
    let mut screen = Dictionary::new();
    screen.insert("resourceID".into(), Value::Integer(1.into()));
    screen.insert("transferType".into(), Value::Integer(2.into())); // untake
    screen.insert("transferPriority".into(), Value::Integer(500.into()));
    let mut modes = Dictionary::new();
    modes.insert(
        "resources".into(),
        Value::Array(vec![Value::Dictionary(screen)]),
    );
    modes.insert("reasonStr".into(), "host app closed".into());
    modes
}

fn int_u64(value: u64) -> Value {
    Value::Integer(value.into())
}

pub(crate) fn hex_lower(bytes: &[u8]) -> String {
    use std::fmt::Write;
    bytes
        .iter()
        .fold(String::with_capacity(bytes.len() * 2), |mut s, b| {
            let _ = write!(s, "{b:02x}");
            s
        })
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    pub(crate) fn sample() -> ReceiverInfo {
        ReceiverInfo {
            device_id: "9C:12:21:D7:25:80".parse().unwrap(),
            pairing_id: "2B9A4C7E-1F3D-4E5A-8B6C-0D1E2F3A4B5C".into(),
            public_key: [0xAB; 32],
            name: "Test Car".into(),
            model: "CarPlay".into(),
            manufacturer: "Test".into(),
            source_version: SOURCE_VERSION.into(),
            firmware_revision: "0.0.0".into(),
            bluetooth_address: Some("9C:12:21:D7:25:81".parse().unwrap()),
            display: DisplayInfo {
                uuid: "e5f7a68d-7b0f-4305-984b-974f677a150b".into(),
                width_pixels: 1280,
                height_pixels: 720,
                width_mm: 254,
                height_mm: 143,
                max_fps: 60,
                input: InputMode::default(),
            },
            audio_formats: default_audio_formats(),
            night_mode: false,
            right_hand_drive: false,
            oem_app: None,
        }
    }

    #[test]
    fn oem_app_keys_are_advertised_only_when_configured() {
        let mut info = sample();
        let dict = info.info_dictionary();
        assert!(dict.get("oemIcons").is_none() && dict.get("oemIconLabel").is_none());
        info.oem_app = Some(OemApp {
            visible: true,
            label: "Linux".into(),
            icons: vec![
                OemIcon {
                    png: vec![1; 3],
                    width: 120,
                    height: 120,
                    prerendered: true,
                },
                OemIcon {
                    png: vec![2; 5],
                    width: 256,
                    height: 256,
                    prerendered: true,
                },
            ],
        });
        let dict = info.info_dictionary();
        assert_eq!(dict.get("oemIconVisible"), Some(&Value::Boolean(true)));
        assert_eq!(
            dict.get("oemIconLabel").and_then(Value::as_string),
            Some("Linux")
        );
        let icons = dict.get("oemIcons").and_then(Value::as_array).unwrap();
        assert_eq!(icons.len(), 2);
        let first = icons[0].as_dictionary().unwrap();
        assert_eq!(
            first.get("imageData").and_then(Value::as_data),
            Some(&[1u8; 3][..])
        );
        assert_eq!(
            first
                .get("widthPixels")
                .and_then(Value::as_unsigned_integer),
            Some(120)
        );
        assert_eq!(
            first
                .get("heightPixels")
                .and_then(Value::as_unsigned_integer),
            Some(120)
        );
        assert_eq!(first.get("prerendered"), Some(&Value::Boolean(true)));
        assert_eq!(
            dict.get("oemIcon").and_then(Value::as_data),
            Some(&[2u8; 5][..])
        );
    }

    #[test]
    fn input_modes_declare_features_and_primary_device() {
        assert_eq!(
            (
                InputMode::Touch.features(),
                InputMode::Touch.primary_input_device()
            ),
            (0x0A, 1)
        );
        assert_eq!(
            (
                InputMode::Knob.features(),
                InputMode::Knob.primary_input_device()
            ),
            (0x0A, 3)
        );
        assert_eq!(
            (
                InputMode::KnobOnly.features(),
                InputMode::KnobOnly.primary_input_device()
            ),
            (0x02, 3)
        );
    }

    #[test]
    fn features_match_known_good_value() {
        assert_eq!(ReceiverInfo::features_txt(), "0x44540380,0x61");
    }

    #[test]
    fn mac_address_parses_formats_and_folds() {
        let mac: MacAddress = "00:E0:4C:02:8A:67".parse().unwrap();
        assert_eq!(mac.as_u64(), 963_347_909_223);
        assert_eq!(mac.to_string(), "00:E0:4C:02:8A:67");
        assert!("00:E0:4C:02:8A".parse::<MacAddress>().is_err());
        assert!("00:E0:4C:02:8A:67:00".parse::<MacAddress>().is_err());
        assert!("zz:E0:4C:02:8A:67".parse::<MacAddress>().is_err());
    }

    #[test]
    fn txt_and_info_agree() {
        let info = sample();
        let txt: std::collections::HashMap<_, _> = info.txt_record().into_iter().collect();
        let dict = info.info_dictionary();
        assert_eq!(
            dict.get("deviceID").and_then(Value::as_string),
            Some(txt["deviceid"].as_str())
        );
        assert_eq!(
            dict.get("features").and_then(Value::as_unsigned_integer),
            Some(FEATURES)
        );
        assert_eq!(txt["pk"].len(), 64);
        assert_eq!(txt["pi"], info.pairing_id);
    }

    #[test]
    fn info_declares_display_hid_and_audio() {
        let dict = sample().info_dictionary();
        let displays = dict.get("displays").and_then(Value::as_array).unwrap();
        let display = displays[0].as_dictionary().unwrap();
        assert_eq!(
            display
                .get("widthPixels")
                .and_then(Value::as_signed_integer),
            Some(1280)
        );
        let hid = dict.get("hidDevices").and_then(Value::as_array).unwrap();
        assert!(hid.iter().all(|d| {
            d.as_dictionary()
                .and_then(|d| d.get("displayUUID"))
                .and_then(Value::as_string)
                == Some("e5f7a68d-7b0f-4305-984b-974f677a150b")
        }));
        let formats = dict.get("audioFormats").and_then(Value::as_array).unwrap();
        let row = |kind: i64, audio_type: &str| {
            formats
                .iter()
                .filter_map(Value::as_dictionary)
                .find(|d| {
                    d.get("type").and_then(Value::as_signed_integer) == Some(kind)
                        && d.get("audioType").and_then(Value::as_string) == Some(audio_type)
                })
                .map(|d| {
                    let get = |key| {
                        d.get(key)
                            .and_then(Value::as_unsigned_integer)
                            .unwrap_or_default()
                    };
                    (get("audioInputFormats"), get("audioOutputFormats"))
                })
                .unwrap()
        };
        // The field-tested Wi-Fi table: AAC-LC 48 kHz for music, Opus (plus PCM) both ways
        // for calls and Siri.
        assert_eq!(formats.len(), 9);
        assert_eq!(row(102, "media"), (0, 0x80_0000));
        assert_eq!(row(100, "telephony"), (0x7000_4154, 0x7000_4154));
        assert_eq!(row(100, "speechRecognition"), (0x7000_4154, 0x7000_4154));
        assert_eq!(row(100, "default"), (0x7000_4154, 0x7000_C3FC));
        assert_eq!(row(101, "default"), (0, 0x7000_C3FC));
        let latencies = dict
            .get("audioLatencies")
            .and_then(Value::as_array)
            .unwrap();
        assert_eq!(latencies.len(), AUDIO_LATENCY_SELECTORS.len());
        let last = latencies[8].as_dictionary().unwrap();
        assert_eq!(
            last.get("type").and_then(Value::as_signed_integer),
            Some(102)
        );
        assert_eq!(
            last.get("audioType").and_then(Value::as_string),
            Some("default")
        );
        let first = latencies[0].as_dictionary().unwrap();
        assert!(first.get("audioType").is_none());
        assert!(dict.get("modes").is_some());
    }

    #[test]
    fn txt_wire_is_length_prefixed() {
        let wire = sample().txt_wire();
        let first_len = usize::from(wire[0]);
        assert_eq!(&wire[1..=first_len], b"deviceid=9C:12:21:D7:25:80");
    }
}
