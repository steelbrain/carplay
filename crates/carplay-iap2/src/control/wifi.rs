//! The Wi-Fi messages: AccessoryWiFiConfigurationInformation (0x5703), the accessory's
//! network, sent in answer to RequestAccessoryWiFiConfigurationInformation (0x5702); and
//! RequestWiFiInformation (0x5700) with its answer WiFiInformation (0x5701), the device's own
//! network.

use std::fmt;

use super::ids::{msg, wifi_configuration as p, wifi_information as info};
use super::{Message, MessageError, Param};

/// SecurityType of 0x5703 (parameter 3).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WifiSecurityType {
    /// Open network.
    None,
    /// WEP.
    Wep,
    /// WPA/WPA2 Personal. Used for every WPA2-PSK access point.
    WpaPersonal,
    /// A value this implementation does not know.
    Other(u8),
}

impl WifiSecurityType {
    /// Wire value.
    pub const fn to_byte(self) -> u8 {
        match self {
            Self::None => 0,
            Self::Wep => 1,
            Self::WpaPersonal => 2,
            Self::Other(b) => b,
        }
    }

    /// Parses a wire value.
    pub const fn from_byte(b: u8) -> Self {
        match b {
            0 => Self::None,
            1 => Self::Wep,
            2 => Self::WpaPersonal,
            other => Self::Other(other),
        }
    }
}

/// AccessoryWiFiConfigurationInformation (0x5703).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AccessoryWifiConfiguration {
    /// Parameter 1.
    pub ssid: String,
    /// Parameter 2.
    pub passphrase: String,
    /// Parameter 3.
    pub security_type: WifiSecurityType,
    /// Parameter 4. Omitted when `None`; channel 0 and omission both work.
    pub channel: Option<u8>,
}

impl AccessoryWifiConfiguration {
    /// Builds the 0x5703 message.
    pub fn to_message(&self) -> Message {
        let mut params = vec![
            Param::utf8(p::SSID, &self.ssid),
            Param::utf8(p::PASSPHRASE, &self.passphrase),
            Param::u8(p::SECURITY_TYPE, self.security_type.to_byte()),
        ];
        if let Some(channel) = self.channel {
            params.push(Param::u8(p::CHANNEL, channel));
        }
        Message::new(msg::ACCESSORY_WIFI_CONFIGURATION_INFORMATION, params)
    }

    /// Parses a 0x5703 message. SSID, passphrase and security type are required.
    pub fn from_message(message: &Message) -> Result<Self, MessageError> {
        message.expect_id(msg::ACCESSORY_WIFI_CONFIGURATION_INFORMATION)?;
        Ok(Self {
            ssid: message.require(p::SSID)?.as_utf8()?.to_owned(),
            passphrase: message.require(p::PASSPHRASE)?.as_utf8()?.to_owned(),
            security_type: WifiSecurityType::from_byte(message.require(p::SECURITY_TYPE)?.as_u8()?),
            channel: message.param(p::CHANNEL).map(Param::as_u8).transpose()?,
        })
    }
}

/// RequestWiFiInformation (0x5700): asks the device for the Wi-Fi network it is on. No
/// parameters. iOS asks the user whether to share the network before it answers with
/// [`WifiInformation`] (0x5701).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct RequestWifiInformation;

impl RequestWifiInformation {
    /// Builds the 0x5700 message.
    pub fn to_message(self) -> Message {
        Message::new(msg::REQUEST_WIFI_INFORMATION, Vec::new())
    }
}

/// Status of WiFiInformation (0x5701, parameter 0).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WifiInformationStatus {
    /// 0: the network follows.
    Success,
    /// 1: the user declined to share it.
    UserDeclined,
    /// 2: no network information available.
    Unavailable,
    /// A value this implementation does not know.
    Other(u8),
}

impl WifiInformationStatus {
    /// Wire value.
    pub const fn to_byte(self) -> u8 {
        match self {
            Self::Success => 0,
            Self::UserDeclined => 1,
            Self::Unavailable => 2,
            Self::Other(b) => b,
        }
    }

    /// Parses a wire value.
    pub const fn from_byte(b: u8) -> Self {
        match b {
            0 => Self::Success,
            1 => Self::UserDeclined,
            2 => Self::Unavailable,
            other => Self::Other(other),
        }
    }
}

/// How WiFiInformation (0x5701) numbers its parameters after the status: one of
/// two layouts.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WifiInformationLayout {
    /// 1 SSID, 2 passphrase.
    SsidFirst,
    /// 1 security type, 2 SSID, 3 passphrase.
    SecurityFirst,
}

/// WiFiInformation (0x5701): the device's answer to RequestWiFiInformation (0x5700).
///
/// [`WifiInformation::from_message`] reads either layout. Parameter 1 is the SSID in one
/// and the security type in the other, and parameter 2 the passphrase or the SSID, so the
/// layout is decided from the content: a parameter 1 of a single byte below 0x20 (a
/// security value; a NUL-terminated string of one byte would be empty, which no SSID is),
/// or no parameter 1 but a parameter 3, means security first; anything else is read as SSID
/// first, and a parameter 3 beside a text parameter 1 is ignored.
///
/// `Debug` output leaves the passphrase out.
#[derive(Clone, PartialEq, Eq)]
pub struct WifiInformation {
    /// Parameter 0.
    pub status: WifiInformationStatus,
    /// The device's SSID; `None` when not given (or not a success).
    pub ssid: Option<String>,
    /// The device's passphrase; `None` when not given.
    pub passphrase: Option<String>,
    /// The security type, which only the security-first layout carries.
    pub security_type: Option<WifiSecurityType>,
    /// The layout the network was read in (or is written in); `None` when only the status
    /// was present.
    pub layout: Option<WifiInformationLayout>,
}

impl fmt::Debug for WifiInformation {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("WifiInformation")
            .field("status", &self.status)
            .field("ssid", &self.ssid)
            .field(
                "passphrase",
                &self.passphrase.as_ref().map(|_| "<redacted>"),
            )
            .field("security_type", &self.security_type)
            .field("layout", &self.layout)
            .finish()
    }
}

impl WifiInformation {
    /// An answer with only a status (a refusal, or nothing to share).
    pub const fn status_only(status: WifiInformationStatus) -> Self {
        Self {
            status,
            ssid: None,
            passphrase: None,
            security_type: None,
            layout: None,
        }
    }

    /// Builds the 0x5701 message in [`WifiInformation::layout`] (SSID first if `None`);
    /// absent fields are left out.
    pub fn to_message(&self) -> Message {
        let mut params = vec![Param::u8(info::STATUS, self.status.to_byte())];
        let text = |id: u16, value: &Option<String>| value.as_deref().map(|v| Param::utf8(id, v));
        match self.layout.unwrap_or(WifiInformationLayout::SsidFirst) {
            WifiInformationLayout::SsidFirst => {
                params.extend(text(info::ssid_first::SSID, &self.ssid));
                params.extend(text(info::ssid_first::PASSPHRASE, &self.passphrase));
            }
            WifiInformationLayout::SecurityFirst => {
                params.extend(self.security_type.map(|security| {
                    Param::u8(info::security_first::SECURITY_TYPE, security.to_byte())
                }));
                params.extend(text(info::security_first::SSID, &self.ssid));
                params.extend(text(info::security_first::PASSPHRASE, &self.passphrase));
            }
        }
        Message::new(msg::WIFI_INFORMATION, params)
    }

    /// Parses a 0x5701 message. The status is required. After a status other than
    /// success the rest is ignored; after success, an empty SSID or passphrase reads as
    /// absent. See the type docs for how the layout is told apart.
    pub fn from_message(message: &Message) -> Result<Self, MessageError> {
        message.expect_id(msg::WIFI_INFORMATION)?;
        let status = WifiInformationStatus::from_byte(message.require(info::STATUS)?.as_u8()?);
        if status != WifiInformationStatus::Success {
            return Ok(Self::status_only(status));
        }
        let first = message.param(info::ssid_first::SSID);
        let third = message.param(info::security_first::PASSPHRASE);
        let security_first = match first {
            Some(param) => matches!(param.data.as_ref(), [b] if *b < 0x20),
            None => third.is_some(),
        };
        let text = |id: u16| -> Result<Option<String>, MessageError> {
            Ok(message
                .param(id)
                .map(Param::as_utf8)
                .transpose()?
                .filter(|value| !value.is_empty())
                .map(str::to_owned))
        };
        let parsed = if security_first {
            Self {
                status,
                security_type: message
                    .param(info::security_first::SECURITY_TYPE)
                    .map(Param::as_u8)
                    .transpose()?
                    .map(WifiSecurityType::from_byte),
                ssid: text(info::security_first::SSID)?,
                passphrase: text(info::security_first::PASSPHRASE)?,
                layout: Some(WifiInformationLayout::SecurityFirst),
            }
        } else {
            Self {
                status,
                security_type: None,
                ssid: text(info::ssid_first::SSID)?,
                passphrase: text(info::ssid_first::PASSPHRASE)?,
                layout: Some(WifiInformationLayout::SsidFirst),
            }
        };
        if parsed.ssid.is_none() && parsed.passphrase.is_none() && parsed.security_type.is_none() {
            return Ok(Self::status_only(status));
        }
        Ok(parsed)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn encodes_exact_bytes() {
        let config = AccessoryWifiConfiguration {
            ssid: "CarAP".into(),
            passphrase: "secret12".into(),
            security_type: WifiSecurityType::WpaPersonal,
            channel: Some(36),
        };
        let bytes = config.to_message().encode().unwrap();
        let expected = hex::decode(concat!(
            "404000275703",               // header, length 39
            "000a0001436172415000",       // 1 SSID "CarAP"
            "000d0002736563726574313200", // 2 passphrase "secret12"
            "0005000302",                 // 3 security: WPA/WPA2 Personal
            "0005000424",                 // 4 channel 36
        ))
        .unwrap();
        assert_eq!(bytes.as_ref(), expected.as_slice());
        assert_eq!(
            AccessoryWifiConfiguration::from_message(&Message::decode(&bytes).unwrap()),
            Ok(config)
        );
    }

    #[test]
    fn channel_is_optional() {
        let config = AccessoryWifiConfiguration {
            ssid: "a".into(),
            passphrase: "b".into(),
            security_type: WifiSecurityType::WpaPersonal,
            channel: None,
        };
        let message = config.to_message();
        assert_eq!(message.params.len(), 3);
        assert_eq!(
            AccessoryWifiConfiguration::from_message(&message),
            Ok(config)
        );
    }

    /// Parses a 0x5701 with these parameters (hex, spaces ignored).
    fn answer(hex_params: &str) -> Result<WifiInformation, MessageError> {
        let params = hex::decode(hex_params.replace(' ', "")).unwrap();
        let mut bytes = vec![0x40, 0x40];
        bytes.extend_from_slice(&u16::try_from(params.len() + 6).unwrap().to_be_bytes());
        bytes.extend_from_slice(&[0x57, 0x01]);
        bytes.extend_from_slice(&params);
        WifiInformation::from_message(&Message::decode(&bytes).unwrap())
    }

    #[test]
    fn request_has_no_parameters() {
        let bytes = RequestWifiInformation.to_message().encode().unwrap();
        assert_eq!(bytes.as_ref(), hex::decode("404000065700").unwrap());
    }

    #[test]
    fn reads_the_ssid_first_layout() {
        let bytes = hex::decode(concat!(
            "404000265701",                         // header, length 38
            "0005000000",                           // 0 status: success
            "00090001486f6d6500",                   // 1 SSID "Home"
            "00120002636f727265637420686f72736500", // 2 passphrase "correct horse"
        ))
        .unwrap();
        let parsed = WifiInformation::from_message(&Message::decode(&bytes).unwrap()).unwrap();
        let expected = WifiInformation {
            status: WifiInformationStatus::Success,
            ssid: Some("Home".into()),
            passphrase: Some("correct horse".into()),
            security_type: None,
            layout: Some(WifiInformationLayout::SsidFirst),
        };
        assert_eq!(parsed, expected);
        assert_eq!(expected.to_message().encode().unwrap(), bytes);
        assert!(!format!("{parsed:?}").contains("correct horse"));
    }

    #[test]
    fn reads_the_security_first_layout() {
        let bytes = hex::decode(concat!(
            "4040002b5701",                         // header, length 43
            "0005000000",                           // 0 status: success
            "0005000102",                           // 1 security: WPA/WPA2 Personal
            "00090002486f6d6500",                   // 2 SSID "Home"
            "00120003636f727265637420686f72736500", // 3 passphrase "correct horse"
        ))
        .unwrap();
        let parsed = WifiInformation::from_message(&Message::decode(&bytes).unwrap()).unwrap();
        let expected = WifiInformation {
            status: WifiInformationStatus::Success,
            ssid: Some("Home".into()),
            passphrase: Some("correct horse".into()),
            security_type: Some(WifiSecurityType::WpaPersonal),
            layout: Some(WifiInformationLayout::SecurityFirst),
        };
        assert_eq!(parsed, expected);
        assert_eq!(expected.to_message().encode().unwrap(), bytes);
    }

    #[test]
    fn the_layout_follows_the_content() {
        // Security first without a passphrase (an open network): parameter 1 is one byte.
        let open = answer("0005000000 0005000100 00090002486f6d6500").unwrap();
        assert_eq!(
            (open.ssid.as_deref(), open.passphrase, open.security_type),
            (Some("Home"), None, Some(WifiSecurityType::None))
        );
        // A one-character SSID, with or without its NUL, is text, not a security value.
        let short = answer("0005000000 000600014100 0005000241").unwrap();
        assert_eq!(
            (short.ssid.as_deref(), short.passphrase.as_deref()),
            (Some("A"), Some("A"))
        );
        let unterminated = answer("0005000000 0005000141").unwrap();
        assert_eq!(
            (unterminated.ssid.as_deref(), unterminated.layout),
            (Some("A"), Some(WifiInformationLayout::SsidFirst))
        );
        // Security first with parameter 1 left out.
        let no_security =
            answer("0005000000 00090002486f6d6500 000d0003736563726574313200").unwrap();
        assert_eq!(
            (
                no_security.ssid.as_deref(),
                no_security.passphrase.as_deref(),
                no_security.layout
            ),
            (
                Some("Home"),
                Some("secret12"),
                Some(WifiInformationLayout::SecurityFirst)
            )
        );
        // Empty strings read as absent.
        let empty = answer("0005000000 00090001486f6d6500 0005000200").unwrap();
        assert_eq!(
            (empty.ssid.as_deref(), empty.passphrase),
            (Some("Home"), None)
        );
        // Unknown parameters are ignored, including a 3 beside a text parameter 1.
        let extra = answer("0005000000 00090001486f6d6500 0005000700 0005000300").unwrap();
        assert_eq!(
            (extra.ssid.as_deref(), extra.layout),
            (Some("Home"), Some(WifiInformationLayout::SsidFirst))
        );
    }

    #[test]
    fn refusals_carry_only_the_status() {
        for (status, expected) in [
            ("01", WifiInformationStatus::UserDeclined),
            ("02", WifiInformationStatus::Unavailable),
            ("07", WifiInformationStatus::Other(7)),
        ] {
            // Anything after a refusal is ignored, even if malformed.
            let parsed = answer(&format!("00050000{status} 0006000100ff")).unwrap();
            assert_eq!(parsed, WifiInformation::status_only(expected));
        }
        assert_eq!(
            WifiInformation::status_only(WifiInformationStatus::UserDeclined)
                .to_message()
                .encode()
                .unwrap()
                .as_ref(),
            hex::decode("4040000b57010005000001").unwrap()
        );
        // Success with nothing after it.
        assert_eq!(
            answer("0005000000").unwrap(),
            WifiInformation::status_only(WifiInformationStatus::Success)
        );
    }

    #[test]
    fn malformed_answers_are_errors() {
        // No status.
        assert!(matches!(
            answer("00090001486f6d6500"),
            Err(MessageError::MissingParam { .. })
        ));
        // A two-byte status.
        assert!(matches!(
            answer("000600000000"),
            Err(MessageError::BadParam { .. })
        ));
        // An SSID that is not UTF-8.
        assert!(matches!(
            answer("0005000000 0007000148ff00"),
            Err(MessageError::BadParam { .. })
        ));
        // Security first (no parameter 1) with a passphrase that is not UTF-8.
        assert!(matches!(
            answer("0005000000 00090002486f6d6500 0006000361fe"),
            Err(MessageError::BadParam { .. })
        ));
        // A parameter 1 too long for a security value is read as an SSID.
        let two = answer("0005000000 000600014142 00090002486f6d6500 0005000300").unwrap();
        assert_eq!(two.ssid.as_deref(), Some("AB"));
        // Another message.
        assert!(matches!(
            WifiInformation::from_message(&RequestWifiInformation.to_message()),
            Err(MessageError::WrongMessage { .. })
        ));
    }
}
