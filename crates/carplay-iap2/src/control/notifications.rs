//! Device notifications in the 0x4E00 range.

use super::ids::{
    device_time, device_transport_identifiers as transport, device_update, msg,
    wireless_carplay_update,
};
use super::{Message, MessageError, Param};

fn optional_text(message: &Message, id: u16) -> Result<Option<String>, MessageError> {
    message
        .param(id)
        .map(|param| param.as_utf8().map(str::to_owned))
        .transpose()
}

fn single_text(message: &Message, id: u16) -> Result<String, MessageError> {
    message.expect_id(id)?;
    Ok(message.require(device_update::VALUE)?.as_utf8()?.to_owned())
}

/// WirelessCarPlayUpdate (0x4E0D): whether wireless CarPlay is available on the device.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct WirelessCarPlayUpdate {
    /// Status 1 (available) versus 0 (unavailable).
    pub available: bool,
}

impl WirelessCarPlayUpdate {
    /// Builds the 0x4E0D message.
    pub fn to_message(self) -> Message {
        Message::new(
            msg::WIRELESS_CARPLAY_UPDATE,
            vec![Param::u8(
                wireless_carplay_update::STATUS,
                u8::from(self.available),
            )],
        )
    }

    /// Parses a 0x4E0D message. Parameters other than the status are ignored.
    pub fn from_message(message: &Message) -> Result<Self, MessageError> {
        message.expect_id(msg::WIRELESS_CARPLAY_UPDATE)?;
        Ok(Self {
            available: message.require(wireless_carplay_update::STATUS)?.as_u8()? == 1,
        })
    }
}

/// DeviceTransportIdentifierNotification (0x4E0E): identifiers to recognise the device on
/// other transports. The Bluetooth one is the key to store for later reconnects.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DeviceTransportIdentifiers {
    /// The device's Bluetooth identifier, e.g. `"AA:BB:CC:DD:EE:01"`.
    pub bluetooth: Option<String>,
    /// The device's USB identifier.
    pub usb: Option<String>,
}

impl DeviceTransportIdentifiers {
    /// Builds the 0x4E0E message.
    pub fn to_message(&self) -> Message {
        let mut params = Vec::new();
        if let Some(bluetooth) = &self.bluetooth {
            params.push(Param::utf8(transport::BLUETOOTH, bluetooth));
        }
        if let Some(usb) = &self.usb {
            params.push(Param::utf8(transport::USB, usb));
        }
        Message::new(msg::DEVICE_TRANSPORT_IDENTIFIER_NOTIFICATION, params)
    }

    /// Parses a 0x4E0E message.
    pub fn from_message(message: &Message) -> Result<Self, MessageError> {
        message.expect_id(msg::DEVICE_TRANSPORT_IDENTIFIER_NOTIFICATION)?;
        Ok(Self {
            bluetooth: optional_text(message, transport::BLUETOOTH)?,
            usb: optional_text(message, transport::USB)?,
        })
    }
}

/// DeviceInformationUpdate (0x4E09): the device's name.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DeviceInformationUpdate {
    /// Device name.
    pub name: String,
}

impl DeviceInformationUpdate {
    /// Builds the 0x4E09 message.
    pub fn to_message(&self) -> Message {
        Message::new(
            msg::DEVICE_INFORMATION_UPDATE,
            vec![Param::utf8(device_update::VALUE, &self.name)],
        )
    }

    /// Parses a 0x4E09 message.
    pub fn from_message(message: &Message) -> Result<Self, MessageError> {
        single_text(message, msg::DEVICE_INFORMATION_UPDATE).map(|name| Self { name })
    }
}

/// DeviceLanguageUpdate (0x4E0A): the device's language.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DeviceLanguageUpdate {
    /// Language code, e.g. `"en"`.
    pub language: String,
}

impl DeviceLanguageUpdate {
    /// Builds the 0x4E0A message.
    pub fn to_message(&self) -> Message {
        Message::new(
            msg::DEVICE_LANGUAGE_UPDATE,
            vec![Param::utf8(device_update::VALUE, &self.language)],
        )
    }

    /// Parses a 0x4E0A message.
    pub fn from_message(message: &Message) -> Result<Self, MessageError> {
        single_text(message, msg::DEVICE_LANGUAGE_UPDATE).map(|language| Self { language })
    }
}

/// DeviceUUIDUpdate (0x4E0C): the device's UUID.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DeviceUuidUpdate {
    /// The UUID as text.
    pub uuid: String,
}

impl DeviceUuidUpdate {
    /// Builds the 0x4E0C message.
    pub fn to_message(&self) -> Message {
        Message::new(
            msg::DEVICE_UUID_UPDATE,
            vec![Param::utf8(device_update::VALUE, &self.uuid)],
        )
    }

    /// Parses a 0x4E0C message.
    pub fn from_message(message: &Message) -> Result<Self, MessageError> {
        single_text(message, msg::DEVICE_UUID_UPDATE).map(|uuid| Self { uuid })
    }
}

/// DeviceTimeUpdate (0x4E0B). The layout comes from a single source, so every field is
/// optional when parsing.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DeviceTimeUpdate {
    /// Seconds (parameter 0).
    pub seconds: Option<u64>,
    /// Time-zone offset in minutes (parameter 1).
    pub time_zone_offset_minutes: Option<i16>,
    /// Daylight-saving offset in minutes (parameter 2).
    pub daylight_saving_offset_minutes: Option<i8>,
}

impl DeviceTimeUpdate {
    /// Builds the 0x4E0B message.
    pub fn to_message(self) -> Message {
        let mut params = Vec::new();
        if let Some(seconds) = self.seconds {
            params.push(Param::u64(device_time::SECONDS, seconds));
        }
        if let Some(offset) = self.time_zone_offset_minutes {
            params.push(Param::i16(device_time::TIME_ZONE_OFFSET_MINUTES, offset));
        }
        if let Some(offset) = self.daylight_saving_offset_minutes {
            params.push(Param::i8(
                device_time::DAYLIGHT_SAVING_OFFSET_MINUTES,
                offset,
            ));
        }
        Message::new(msg::DEVICE_TIME_UPDATE, params)
    }

    /// Parses a 0x4E0B message.
    pub fn from_message(message: &Message) -> Result<Self, MessageError> {
        message.expect_id(msg::DEVICE_TIME_UPDATE)?;
        Ok(Self {
            seconds: message
                .param(device_time::SECONDS)
                .map(Param::as_u64)
                .transpose()?,
            time_zone_offset_minutes: message
                .param(device_time::TIME_ZONE_OFFSET_MINUTES)
                .map(Param::as_i16)
                .transpose()?,
            daylight_saving_offset_minutes: message
                .param(device_time::DAYLIGHT_SAVING_OFFSET_MINUTES)
                .map(Param::as_i8)
                .transpose()?,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn round_trip(message: &Message) -> Message {
        Message::decode(&message.encode().unwrap()).unwrap()
    }

    #[test]
    fn wireless_carplay_update_bytes() {
        let message = WirelessCarPlayUpdate { available: true }.to_message();
        assert_eq!(
            message.encode().unwrap().as_ref(),
            hex::decode("4040000b4e0d0005000001").unwrap()
        );
        assert_eq!(
            WirelessCarPlayUpdate::from_message(&round_trip(&message)),
            Ok(WirelessCarPlayUpdate { available: true })
        );
        let unavailable = Message::new(0x4E0D, vec![Param::u8(0, 0), Param::u16(1, 7)]);
        assert_eq!(
            WirelessCarPlayUpdate::from_message(&unavailable),
            Ok(WirelessCarPlayUpdate { available: false })
        );
    }

    #[test]
    fn transport_identifiers_bytes() {
        let ids = DeviceTransportIdentifiers {
            bluetooth: Some("AA:BB".into()),
            usb: Some("0-1".into()),
        };
        let bytes = ids.to_message().encode().unwrap();
        assert_eq!(
            bytes.as_ref(),
            hex::decode(concat!(
                "404000184e0e",         // header, length 24
                "000a000041413a424200", // 0 Bluetooth "AA:BB"
                "00080001302d3100",     // 1 USB "0-1"
            ))
            .unwrap()
        );
        assert_eq!(
            DeviceTransportIdentifiers::from_message(&Message::decode(&bytes).unwrap()),
            Ok(ids)
        );
        let only_bt = Message::new(0x4E0E, vec![Param::utf8(0, "x")]);
        assert_eq!(
            DeviceTransportIdentifiers::from_message(&only_bt),
            Ok(DeviceTransportIdentifiers {
                bluetooth: Some("x".into()),
                usb: None
            })
        );
    }

    #[test]
    fn single_text_updates_bytes() {
        let name = DeviceInformationUpdate { name: "Ph".into() }.to_message();
        assert_eq!(
            name.encode().unwrap().as_ref(),
            hex::decode("4040000d4e0900070000506800").unwrap()
        );
        assert_eq!(
            DeviceInformationUpdate::from_message(&round_trip(&name)),
            Ok(DeviceInformationUpdate { name: "Ph".into() })
        );
        let language = DeviceLanguageUpdate {
            language: "en".into(),
        };
        assert_eq!(
            DeviceLanguageUpdate::from_message(&round_trip(&language.to_message())),
            Ok(language)
        );
        let uuid = DeviceUuidUpdate { uuid: "U-1".into() };
        assert_eq!(
            DeviceUuidUpdate::from_message(&round_trip(&uuid.to_message())),
            Ok(uuid)
        );
        assert!(matches!(
            DeviceLanguageUpdate::from_message(&name),
            Err(MessageError::WrongMessage { .. })
        ));
    }

    #[test]
    fn device_time_bytes() {
        let time = DeviceTimeUpdate {
            seconds: Some(0x0102_0304_0506_0708),
            time_zone_offset_minutes: Some(-300),
            daylight_saving_offset_minutes: Some(60),
        };
        let bytes = time.to_message().encode().unwrap();
        assert_eq!(
            bytes.as_ref(),
            hex::decode(concat!(
                "4040001d4e0b",             // header, length 29
                "000c00000102030405060708", // 0 seconds
                "00060001fed4",             // 1 -300 minutes
                "000500023c",               // 2 60 minutes
            ))
            .unwrap()
        );
        assert_eq!(
            DeviceTimeUpdate::from_message(&Message::decode(&bytes).unwrap()),
            Ok(time)
        );
    }
}
