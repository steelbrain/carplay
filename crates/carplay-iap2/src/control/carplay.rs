//! The simplified CarPlay connection flow (iOS 14+): CarPlayAvailability (0x4300) from the
//! device and CarPlayStartSession (0x4301) from the accessory, which hands over the
//! AirPlay endpoint so the device needs no Bonjour discovery.

use super::ids::{carplay_availability as avail, carplay_start_session as start, msg};
use super::message::{find_param, require_in_group};
use super::{Message, MessageError, Param};

/// One transport's entry in [`CarPlayAvailability`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TransportAvailability {
    /// CarPlay is available over this transport.
    pub available: bool,
    /// The device's identifier on this transport (USB for wired, Bluetooth for wireless).
    pub transport_identifier: Option<String>,
}

impl TransportAvailability {
    fn to_param(&self, id: u16) -> Result<Param, MessageError> {
        let mut sub = vec![Param::bool(avail::availability::AVAILABLE, self.available)];
        if let Some(identifier) = &self.transport_identifier {
            sub.push(Param::utf8(
                avail::availability::TRANSPORT_IDENTIFIER,
                identifier,
            ));
        }
        Param::group(id, &sub)
    }

    fn from_param(param: &Param) -> Result<Self, MessageError> {
        let sub = param.as_group()?;
        Ok(Self {
            available: require_in_group(
                &sub,
                param.id,
                avail::availability::AVAILABLE,
                "availability group lacks its status",
            )?
            .as_bool()?,
            transport_identifier: find_param(&sub, avail::availability::TRANSPORT_IDENTIFIER)
                .map(|s| s.as_utf8().map(str::to_owned))
                .transpose()?,
        })
    }
}

/// CarPlayAvailability (0x4300).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CarPlayAvailability {
    /// Wired (USB) availability, parameter 0.
    pub wired: Option<TransportAvailability>,
    /// Wireless availability, parameter 1.
    pub wireless: Option<TransportAvailability>,
    /// Theme assets available, parameter 2.
    pub theme_assets_available: Option<bool>,
}

impl CarPlayAvailability {
    /// Builds the 0x4300 message.
    pub fn to_message(&self) -> Result<Message, MessageError> {
        let mut params = Vec::new();
        if let Some(wired) = &self.wired {
            params.push(wired.to_param(avail::WIRED)?);
        }
        if let Some(wireless) = &self.wireless {
            params.push(wireless.to_param(avail::WIRELESS)?);
        }
        if let Some(theme) = self.theme_assets_available {
            params.push(Param::group(
                avail::THEME_ASSETS,
                &[Param::bool(avail::availability::AVAILABLE, theme)],
            )?);
        }
        Ok(Message::new(msg::CARPLAY_AVAILABILITY, params))
    }

    /// Parses a 0x4300 message.
    pub fn from_message(message: &Message) -> Result<Self, MessageError> {
        message.expect_id(msg::CARPLAY_AVAILABILITY)?;
        Ok(Self {
            wired: message
                .param(avail::WIRED)
                .map(TransportAvailability::from_param)
                .transpose()?,
            wireless: message
                .param(avail::WIRELESS)
                .map(TransportAvailability::from_param)
                .transpose()?,
            theme_assets_available: message
                .param(avail::THEME_ASSETS)
                .map(|param| {
                    let sub = param.as_group()?;
                    require_in_group(
                        &sub,
                        avail::THEME_ASSETS,
                        avail::availability::AVAILABLE,
                        "theme assets group lacks its status",
                    )?
                    .as_bool()
                })
                .transpose()?,
        })
    }
}

/// The wireless group of [`CarPlayStartSession`] (parameter 1).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WirelessSessionEndpoint {
    /// Access point SSID (sub-parameter 0).
    pub ssid: String,
    /// Access point passphrase (sub-parameter 1).
    pub passphrase: String,
    /// Access point channel (sub-parameter 2).
    pub channel: Option<u8>,
    /// The accessory's addresses on the access point, as text (sub-parameter 3, one each).
    pub ip_addresses: Vec<String>,
    /// Security type (sub-parameter 4): 3 WPA3 transition, 4 WPA3 only; omitted for WPA2.
    pub security_type: Option<u8>,
}

impl WirelessSessionEndpoint {
    fn to_param(&self) -> Result<Param, MessageError> {
        let mut sub = vec![
            Param::utf8(start::wireless::SSID, &self.ssid),
            Param::utf8(start::wireless::PASSPHRASE, &self.passphrase),
        ];
        if let Some(channel) = self.channel {
            sub.push(Param::u8(start::wireless::CHANNEL, channel));
        }
        sub.extend(
            self.ip_addresses
                .iter()
                .map(|address| Param::utf8(start::wireless::IP_ADDRESS, address)),
        );
        if let Some(security) = self.security_type {
            sub.push(Param::u8(start::wireless::SECURITY_TYPE, security));
        }
        Param::group(start::WIRELESS, &sub)
    }

    fn from_param(param: &Param) -> Result<Self, MessageError> {
        let sub = param.as_group()?;
        let text = |id, reason| {
            require_in_group(&sub, start::WIRELESS, id, reason)
                .and_then(|s| s.as_utf8().map(str::to_owned))
        };
        Ok(Self {
            ssid: text(start::wireless::SSID, "wireless group lacks the SSID")?,
            passphrase: text(
                start::wireless::PASSPHRASE,
                "wireless group lacks the passphrase",
            )?,
            channel: find_param(&sub, start::wireless::CHANNEL)
                .map(Param::as_u8)
                .transpose()?,
            ip_addresses: sub
                .iter()
                .filter(|s| s.id == start::wireless::IP_ADDRESS)
                .map(|s| s.as_utf8().map(str::to_owned))
                .collect::<Result<_, _>>()?,
            security_type: find_param(&sub, start::wireless::SECURITY_TYPE)
                .map(Param::as_u8)
                .transpose()?,
        })
    }
}

/// CarPlayStartSession (0x4301): where the device should start the CarPlay session.
///
/// The wired group (parameter 0) is not modelled: this accessory is wireless only.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CarPlayStartSession {
    /// Parameter 1.
    pub wireless: Option<WirelessSessionEndpoint>,
    /// AirPlay port, parameter 2.
    pub port: u32,
    /// AirPlay device identifier (MAC-format string), parameter 3.
    pub device_identifier: String,
    /// AirPlay pairing public key as hex, parameter 4.
    pub public_key: String,
    /// AirPlay source version, parameter 5.
    pub source_version: String,
    /// SDK version, parameter 6.
    pub sdk_version: Option<String>,
    /// Supports mutual authentication, parameter 8.
    pub supports_mutual_authentication: Option<bool>,
}

impl CarPlayStartSession {
    /// Builds the 0x4301 message.
    pub fn to_message(&self) -> Result<Message, MessageError> {
        let mut params = Vec::new();
        if let Some(wireless) = &self.wireless {
            params.push(wireless.to_param()?);
        }
        params.push(Param::u32(start::PORT, self.port));
        params.push(Param::utf8(
            start::DEVICE_IDENTIFIER,
            &self.device_identifier,
        ));
        params.push(Param::utf8(start::PUBLIC_KEY, &self.public_key));
        params.push(Param::utf8(start::SOURCE_VERSION, &self.source_version));
        if let Some(sdk) = &self.sdk_version {
            params.push(Param::utf8(start::SDK_VERSION, sdk));
        }
        if let Some(mutual) = self.supports_mutual_authentication {
            params.push(Param::bool(start::SUPPORTS_MUTUAL_AUTHENTICATION, mutual));
        }
        Ok(Message::new(msg::CARPLAY_START_SESSION, params))
    }

    /// Parses a 0x4301 message. Port, device identifier, public key and source version are
    /// required.
    pub fn from_message(message: &Message) -> Result<Self, MessageError> {
        message.expect_id(msg::CARPLAY_START_SESSION)?;
        let text = |id| {
            message
                .require(id)
                .and_then(|param| param.as_utf8().map(str::to_owned))
        };
        Ok(Self {
            wireless: message
                .param(start::WIRELESS)
                .map(WirelessSessionEndpoint::from_param)
                .transpose()?,
            port: message.require(start::PORT)?.as_u32()?,
            device_identifier: text(start::DEVICE_IDENTIFIER)?,
            public_key: text(start::PUBLIC_KEY)?,
            source_version: text(start::SOURCE_VERSION)?,
            sdk_version: message
                .param(start::SDK_VERSION)
                .map(|param| param.as_utf8().map(str::to_owned))
                .transpose()?,
            supports_mutual_authentication: message
                .param(start::SUPPORTS_MUTUAL_AUTHENTICATION)
                .map(Param::as_bool)
                .transpose()?,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn availability_bytes() {
        let availability = CarPlayAvailability {
            wired: Some(TransportAvailability {
                available: false,
                transport_identifier: None,
            }),
            wireless: Some(TransportAvailability {
                available: true,
                transport_identifier: Some("A:B".into()),
            }),
            theme_assets_available: None,
        };
        let bytes = availability.to_message().unwrap().encode().unwrap();
        assert_eq!(
            bytes.as_ref(),
            hex::decode(concat!(
                "40400020", "4300", // header, length 32
                "00090000", "00050000", "00", // 0 wired {available: 0}
                "00110001", "00050000", "01", // 1 wireless {available: 1,
                "00080001", "413a4200", //   identifier "A:B"}
            ))
            .unwrap()
        );
        assert_eq!(
            CarPlayAvailability::from_message(&Message::decode(&bytes).unwrap()),
            Ok(availability)
        );
    }

    #[test]
    fn start_session_bytes() {
        let session = CarPlayStartSession {
            wireless: Some(WirelessSessionEndpoint {
                ssid: "S".into(),
                passphrase: "P".into(),
                channel: Some(36),
                ip_addresses: vec!["fe80::1".into(), "10.0.0.1".into()],
                security_type: None,
            }),
            port: 7000,
            device_identifier: "AA:BB:CC:DD:EE:FF".into(),
            public_key: "ab".into(),
            source_version: "1.2".into(),
            sdk_version: None,
            supports_mutual_authentication: Some(true),
        };
        let bytes = session.to_message().unwrap().encode().unwrap();
        assert_eq!(
            bytes.as_ref(),
            hex::decode(concat!(
                "404000664301",                                 // header, length 102
                "002e0001",                                     // 1 wireless group
                "000600005300",                                 //   SSID "S"
                "000600015000",                                 //   passphrase "P"
                "0005000224",                                   //   channel 36
                "000c0003666538303a3a3100",                     //   "fe80::1"
                "000d000331302e302e302e3100",                   //   "10.0.0.1"
                "0008000200001b58",                             // 2 port 7000
                "0016000341413a42423a43433a44443a45453a464600", // 3 device id
                "00070004616200",                               // 4 public key "ab"
                "00080005312e3200",                             // 5 source version
                "0005000801",                                   // 8 mutual auth
            ))
            .unwrap()
        );
        assert_eq!(
            CarPlayStartSession::from_message(&Message::decode(&bytes).unwrap()),
            Ok(session)
        );
    }

    #[test]
    fn start_session_requires_endpoint_fields() {
        let message = Message::new(0x4301, vec![Param::u32(2, 7000)]);
        assert_eq!(
            CarPlayStartSession::from_message(&message),
            Err(MessageError::MissingParam {
                message: 0x4301,
                param: 3
            })
        );
    }
}
