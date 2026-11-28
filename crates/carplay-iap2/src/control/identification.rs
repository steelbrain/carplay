//! Identification: IdentificationInformation (0x1D01) and IdentificationRejected (0x1D03).

use super::ids::{
    bluetooth_transport, identification as p, msg, route_guidance_display as rgd,
    transport_component as tc, vehicle_information as vi, wireless_carplay_transport,
};
use super::message::{find_param, require_in_group};
use super::{Message, MessageError, Param};

/// PowerProvidingCapability (0x1D01 parameter 8).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PowerProvidingCapability {
    /// The accessory provides no power (wireless receivers).
    None,
    /// Reserved value 1.
    Reserved,
    /// Advanced power providing (wired head units).
    Advanced,
    /// A value this implementation does not know.
    Other(u8),
}

impl PowerProvidingCapability {
    /// Wire value.
    pub const fn to_byte(self) -> u8 {
        match self {
            Self::None => 0,
            Self::Reserved => 1,
            Self::Advanced => 2,
            Self::Other(b) => b,
        }
    }

    /// Parses a wire value.
    pub const fn from_byte(b: u8) -> Self {
        match b {
            0 => Self::None,
            1 => Self::Reserved,
            2 => Self::Advanced,
            other => Self::Other(other),
        }
    }
}

/// EngineType (vehicle information sub-parameter 2).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EngineType {
    /// Gasoline.
    Gasoline,
    /// Diesel.
    Diesel,
    /// Electric.
    Electric,
    /// Compressed natural gas.
    Cng,
    /// A value this implementation does not know.
    Other(u8),
}

impl EngineType {
    /// Wire value.
    pub const fn to_byte(self) -> u8 {
        match self {
            Self::Gasoline => 0,
            Self::Diesel => 1,
            Self::Electric => 2,
            Self::Cng => 3,
            Self::Other(b) => b,
        }
    }

    /// Parses a wire value.
    pub const fn from_byte(b: u8) -> Self {
        match b {
            0 => Self::Gasoline,
            1 => Self::Diesel,
            2 => Self::Electric,
            3 => Self::Cng,
            other => Self::Other(other),
        }
    }
}

/// BluetoothTransportComponent (0x1D01 parameter 17).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BluetoothTransportComponent {
    /// Component identifier, unique among the accessory's components.
    pub identifier: u16,
    /// Component name.
    pub name: String,
    /// The transport carries iAP2.
    pub supports_iap2: bool,
    /// The accessory's Bluetooth MAC address in display order.
    pub mac_address: [u8; 6],
}

impl BluetoothTransportComponent {
    fn to_param(&self) -> Result<Param, MessageError> {
        let mut sub = vec![
            Param::u16(tc::IDENTIFIER, self.identifier),
            Param::utf8(tc::NAME, &self.name),
        ];
        if self.supports_iap2 {
            sub.push(Param::none(tc::SUPPORTS_IAP2_CONNECTION));
        }
        sub.push(Param::blob(
            bluetooth_transport::MEDIA_ACCESS_CONTROL_ADDRESS,
            self.mac_address.to_vec(),
        ));
        Param::group(p::BLUETOOTH_TRANSPORT_COMPONENT, &sub)
    }

    fn from_param(param: &Param) -> Result<Self, MessageError> {
        let group = p::BLUETOOTH_TRANSPORT_COMPONENT;
        let sub = param.as_group()?;
        let (identifier, name) = component_header(&sub, group)?;
        let mac = require_in_group(
            &sub,
            group,
            bluetooth_transport::MEDIA_ACCESS_CONTROL_ADDRESS,
            "Bluetooth component lacks its MAC address",
        )?;
        let mac_address =
            <[u8; 6]>::try_from(mac.data.as_ref()).map_err(|_| MessageError::BadParam {
                id: group,
                reason: "Bluetooth MAC address is not 6 bytes",
            })?;
        Ok(Self {
            identifier,
            name,
            supports_iap2: find_param(&sub, tc::SUPPORTS_IAP2_CONNECTION).is_some(),
            mac_address,
        })
    }
}

/// WirelessCarPlayTransportComponent (0x1D01 parameter 24).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WirelessCarPlayTransportComponent {
    /// Component identifier, unique among the accessory's components.
    pub identifier: u16,
    /// Component name.
    pub name: String,
    /// The transport carries iAP2.
    pub supports_iap2: bool,
    /// The transport supports CarPlay.
    pub supports_carplay: bool,
}

impl WirelessCarPlayTransportComponent {
    fn to_param(&self) -> Result<Param, MessageError> {
        let mut sub = vec![
            Param::u16(tc::IDENTIFIER, self.identifier),
            Param::utf8(tc::NAME, &self.name),
        ];
        if self.supports_iap2 {
            sub.push(Param::none(tc::SUPPORTS_IAP2_CONNECTION));
        }
        if self.supports_carplay {
            sub.push(Param::none(wireless_carplay_transport::SUPPORTS_CARPLAY));
        }
        Param::group(p::WIRELESS_CARPLAY_TRANSPORT_COMPONENT, &sub)
    }

    fn from_param(param: &Param) -> Result<Self, MessageError> {
        let sub = param.as_group()?;
        let (identifier, name) = component_header(&sub, p::WIRELESS_CARPLAY_TRANSPORT_COMPONENT)?;
        Ok(Self {
            identifier,
            name,
            supports_iap2: find_param(&sub, tc::SUPPORTS_IAP2_CONNECTION).is_some(),
            supports_carplay: find_param(&sub, wireless_carplay_transport::SUPPORTS_CARPLAY)
                .is_some(),
        })
    }
}

/// VehicleInformationComponent (0x1D01 parameter 20).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VehicleInformationComponent {
    /// Component identifier, unique among the accessory's components.
    pub identifier: u16,
    /// Component name.
    pub name: String,
    /// Engine types, one parameter each.
    pub engine_types: Vec<EngineType>,
    /// Display name.
    pub display_name: Option<String>,
}

impl VehicleInformationComponent {
    fn to_param(&self) -> Result<Param, MessageError> {
        let mut sub = vec![
            Param::u16(vi::IDENTIFIER, self.identifier),
            Param::utf8(vi::NAME, &self.name),
        ];
        sub.extend(
            self.engine_types
                .iter()
                .map(|engine| Param::u8(vi::ENGINE_TYPE, engine.to_byte())),
        );
        if let Some(display_name) = &self.display_name {
            sub.push(Param::utf8(vi::DISPLAY_NAME, display_name));
        }
        Param::group(p::VEHICLE_INFORMATION_COMPONENT, &sub)
    }

    fn from_param(param: &Param) -> Result<Self, MessageError> {
        let sub = param.as_group()?;
        let (identifier, name) = component_header(&sub, p::VEHICLE_INFORMATION_COMPONENT)?;
        Ok(Self {
            identifier,
            name,
            engine_types: sub
                .iter()
                .filter(|s| s.id == vi::ENGINE_TYPE)
                .map(|s| s.as_u8().map(EngineType::from_byte))
                .collect::<Result<_, _>>()?,
            display_name: find_param(&sub, vi::DISPLAY_NAME)
                .map(|s| s.as_utf8().map(str::to_owned))
                .transpose()?,
        })
    }
}

/// RouteGuidanceDisplayComponent (0x1D01 parameter 30): a display that shows turn-by-turn
/// guidance. StartRouteGuidanceUpdates (0x5200) names it by identifier. The limits are
/// optional; without the road-name limits the device has been reported to leave road names
/// out, and without the lane guidance limits to send no lane guidance.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RouteGuidanceDisplayComponent {
    /// Component identifier, unique among the accessory's components.
    pub identifier: u16,
    /// Component name.
    pub name: String,
    /// Sub-parameter 2.
    pub max_current_road_name_length: Option<u16>,
    /// Sub-parameter 3.
    pub max_destination_name_length: Option<u16>,
    /// Sub-parameter 4.
    pub max_after_maneuver_road_name_length: Option<u16>,
    /// Sub-parameter 5.
    pub max_maneuver_description_length: Option<u16>,
    /// Sub-parameter 6: maneuvers the accessory keeps.
    pub max_guidance_maneuver_storage_capacity: Option<u16>,
    /// Sub-parameter 7.
    pub max_lane_guidance_description_length: Option<u16>,
    /// Sub-parameter 8: lane guidance entries the accessory keeps.
    pub max_lane_guidance_storage_capacity: Option<u16>,
}

impl RouteGuidanceDisplayComponent {
    fn limits(&self) -> [(u16, Option<u16>); 7] {
        [
            (
                rgd::MAX_CURRENT_ROAD_NAME_LENGTH,
                self.max_current_road_name_length,
            ),
            (
                rgd::MAX_DESTINATION_NAME_LENGTH,
                self.max_destination_name_length,
            ),
            (
                rgd::MAX_AFTER_MANEUVER_ROAD_NAME_LENGTH,
                self.max_after_maneuver_road_name_length,
            ),
            (
                rgd::MAX_MANEUVER_DESCRIPTION_LENGTH,
                self.max_maneuver_description_length,
            ),
            (
                rgd::MAX_GUIDANCE_MANEUVER_STORAGE_CAPACITY,
                self.max_guidance_maneuver_storage_capacity,
            ),
            (
                rgd::MAX_LANE_GUIDANCE_DESCRIPTION_LENGTH,
                self.max_lane_guidance_description_length,
            ),
            (
                rgd::MAX_LANE_GUIDANCE_STORAGE_CAPACITY,
                self.max_lane_guidance_storage_capacity,
            ),
        ]
    }

    fn to_param(&self) -> Result<Param, MessageError> {
        let mut sub = vec![
            Param::u16(rgd::IDENTIFIER, self.identifier),
            Param::utf8(rgd::NAME, &self.name),
        ];
        sub.extend(
            self.limits()
                .into_iter()
                .filter_map(|(id, value)| value.map(|value| Param::u16(id, value))),
        );
        Param::group(p::ROUTE_GUIDANCE_DISPLAY_COMPONENT, &sub)
    }

    fn from_param(param: &Param) -> Result<Self, MessageError> {
        let sub = param.as_group()?;
        let (identifier, name) = component_header(&sub, p::ROUTE_GUIDANCE_DISPLAY_COMPONENT)?;
        let limit = |id| find_param(&sub, id).map(Param::as_u16).transpose();
        Ok(Self {
            identifier,
            name,
            max_current_road_name_length: limit(rgd::MAX_CURRENT_ROAD_NAME_LENGTH)?,
            max_destination_name_length: limit(rgd::MAX_DESTINATION_NAME_LENGTH)?,
            max_after_maneuver_road_name_length: limit(rgd::MAX_AFTER_MANEUVER_ROAD_NAME_LENGTH)?,
            max_maneuver_description_length: limit(rgd::MAX_MANEUVER_DESCRIPTION_LENGTH)?,
            max_guidance_maneuver_storage_capacity: limit(
                rgd::MAX_GUIDANCE_MANEUVER_STORAGE_CAPACITY,
            )?,
            max_lane_guidance_description_length: limit(rgd::MAX_LANE_GUIDANCE_DESCRIPTION_LENGTH)?,
            max_lane_guidance_storage_capacity: limit(rgd::MAX_LANE_GUIDANCE_STORAGE_CAPACITY)?,
        })
    }
}

/// Reads the identifier and name every component group starts with.
fn component_header(sub: &[Param], group: u16) -> Result<(u16, String), MessageError> {
    let identifier =
        require_in_group(sub, group, tc::IDENTIFIER, "component lacks identifier")?.as_u16()?;
    let name = require_in_group(sub, group, tc::NAME, "component lacks name")?
        .as_utf8()?
        .to_owned();
    Ok((identifier, name))
}

/// IdentificationInformation (0x1D01): who the accessory is and what it speaks.
///
/// [`IdentificationInformation::to_message`] emits parameters in ascending ID order, as
/// every known implementation does.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IdentificationInformation {
    /// Parameter 0.
    pub name: String,
    /// Parameter 1.
    pub model_identifier: String,
    /// Parameter 2.
    pub manufacturer: String,
    /// Parameter 3.
    pub serial_number: String,
    /// Parameter 4.
    pub firmware_version: String,
    /// Parameter 5.
    pub hardware_version: String,
    /// Parameter 6: message identifiers the accessory sends.
    pub messages_sent: Vec<u16>,
    /// Parameter 7: message identifiers the accessory accepts.
    pub messages_received: Vec<u16>,
    /// Parameter 8.
    pub power_providing_capability: PowerProvidingCapability,
    /// Parameter 9, in milliamperes.
    pub maximum_current_drawn_ma: u16,
    /// Parameter 12.
    pub current_language: String,
    /// Parameter 13, one parameter per language.
    pub supported_languages: Vec<String>,
    /// Parameter 17.
    pub bluetooth_transport: Option<BluetoothTransportComponent>,
    /// Parameter 20.
    pub vehicle_information: Option<VehicleInformationComponent>,
    /// Parameter 24.
    pub wireless_carplay_transport: Option<WirelessCarPlayTransportComponent>,
    /// Parameter 30, one parameter per component.
    pub route_guidance_displays: Vec<RouteGuidanceDisplayComponent>,
    /// Parameter 34.
    pub product_plan_uid: Option<String>,
    /// Parameters this type does not model, kept as received.
    pub other_params: Vec<Param>,
}

/// Parameter IDs [`IdentificationInformation`] models.
const MODELLED: [u16; 17] = [
    p::NAME,
    p::MODEL_IDENTIFIER,
    p::MANUFACTURER,
    p::SERIAL_NUMBER,
    p::FIRMWARE_VERSION,
    p::HARDWARE_VERSION,
    p::MESSAGES_SENT_BY_ACCESSORY,
    p::MESSAGES_RECEIVED_FROM_DEVICE,
    p::POWER_PROVIDING_CAPABILITY,
    p::MAXIMUM_CURRENT_DRAWN_FROM_DEVICE,
    p::CURRENT_LANGUAGE,
    p::SUPPORTED_LANGUAGE,
    p::BLUETOOTH_TRANSPORT_COMPONENT,
    p::VEHICLE_INFORMATION_COMPONENT,
    p::WIRELESS_CARPLAY_TRANSPORT_COMPONENT,
    p::ROUTE_GUIDANCE_DISPLAY_COMPONENT,
    p::PRODUCT_PLAN_UID,
];

impl IdentificationInformation {
    /// Builds the 0x1D01 message, parameters in ascending ID order.
    pub fn to_message(&self) -> Result<Message, MessageError> {
        let mut params = vec![
            Param::utf8(p::NAME, &self.name),
            Param::utf8(p::MODEL_IDENTIFIER, &self.model_identifier),
            Param::utf8(p::MANUFACTURER, &self.manufacturer),
            Param::utf8(p::SERIAL_NUMBER, &self.serial_number),
            Param::utf8(p::FIRMWARE_VERSION, &self.firmware_version),
            Param::utf8(p::HARDWARE_VERSION, &self.hardware_version),
            Param::u16_list(p::MESSAGES_SENT_BY_ACCESSORY, &self.messages_sent),
            Param::u16_list(p::MESSAGES_RECEIVED_FROM_DEVICE, &self.messages_received),
            Param::u8(
                p::POWER_PROVIDING_CAPABILITY,
                self.power_providing_capability.to_byte(),
            ),
            Param::u16(
                p::MAXIMUM_CURRENT_DRAWN_FROM_DEVICE,
                self.maximum_current_drawn_ma,
            ),
            Param::utf8(p::CURRENT_LANGUAGE, &self.current_language),
        ];
        params.extend(
            self.supported_languages
                .iter()
                .map(|language| Param::utf8(p::SUPPORTED_LANGUAGE, language)),
        );
        if let Some(component) = &self.bluetooth_transport {
            params.push(component.to_param()?);
        }
        if let Some(component) = &self.vehicle_information {
            params.push(component.to_param()?);
        }
        if let Some(component) = &self.wireless_carplay_transport {
            params.push(component.to_param()?);
        }
        for component in &self.route_guidance_displays {
            params.push(component.to_param()?);
        }
        if let Some(uid) = &self.product_plan_uid {
            params.push(Param::utf8(p::PRODUCT_PLAN_UID, uid));
        }
        params.extend(self.other_params.iter().cloned());
        // Stable: repeated parameters (languages) keep their order.
        params.sort_by_key(|param| param.id);
        Ok(Message::new(msg::IDENTIFICATION_INFORMATION, params))
    }

    /// Parses a 0x1D01 message. Parameters 0-9 and 12 are required.
    pub fn from_message(message: &Message) -> Result<Self, MessageError> {
        message.expect_id(msg::IDENTIFICATION_INFORMATION)?;
        let text = |id| {
            message
                .require(id)
                .and_then(|param| param.as_utf8().map(str::to_owned))
        };
        let optional = |id| message.param(id);
        Ok(Self {
            name: text(p::NAME)?,
            model_identifier: text(p::MODEL_IDENTIFIER)?,
            manufacturer: text(p::MANUFACTURER)?,
            serial_number: text(p::SERIAL_NUMBER)?,
            firmware_version: text(p::FIRMWARE_VERSION)?,
            hardware_version: text(p::HARDWARE_VERSION)?,
            messages_sent: message
                .require(p::MESSAGES_SENT_BY_ACCESSORY)?
                .as_u16_list()?,
            messages_received: message
                .require(p::MESSAGES_RECEIVED_FROM_DEVICE)?
                .as_u16_list()?,
            power_providing_capability: PowerProvidingCapability::from_byte(
                message.require(p::POWER_PROVIDING_CAPABILITY)?.as_u8()?,
            ),
            maximum_current_drawn_ma: message
                .require(p::MAXIMUM_CURRENT_DRAWN_FROM_DEVICE)?
                .as_u16()?,
            current_language: text(p::CURRENT_LANGUAGE)?,
            supported_languages: message
                .params_with_id(p::SUPPORTED_LANGUAGE)
                .map(|param| param.as_utf8().map(str::to_owned))
                .collect::<Result<_, _>>()?,
            bluetooth_transport: optional(p::BLUETOOTH_TRANSPORT_COMPONENT)
                .map(BluetoothTransportComponent::from_param)
                .transpose()?,
            vehicle_information: optional(p::VEHICLE_INFORMATION_COMPONENT)
                .map(VehicleInformationComponent::from_param)
                .transpose()?,
            wireless_carplay_transport: optional(p::WIRELESS_CARPLAY_TRANSPORT_COMPONENT)
                .map(WirelessCarPlayTransportComponent::from_param)
                .transpose()?,
            route_guidance_displays: message
                .params_with_id(p::ROUTE_GUIDANCE_DISPLAY_COMPONENT)
                .map(RouteGuidanceDisplayComponent::from_param)
                .collect::<Result<_, _>>()?,
            product_plan_uid: optional(p::PRODUCT_PLAN_UID)
                .map(|param| param.as_utf8().map(str::to_owned))
                .transpose()?,
            other_params: message
                .params
                .iter()
                .filter(|param| !MODELLED.contains(&param.id))
                .cloned()
                .collect(),
        })
    }
}

/// IdentificationRejected (0x1D03): the device names the 0x1D01 parameters it rejected,
/// one (usually empty) parameter per rejected ID.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IdentificationRejected {
    /// Rejected 0x1D01 parameter IDs, in the order the device listed them.
    pub rejected: Vec<u16>,
}

impl IdentificationRejected {
    /// Builds the 0x1D03 message with an empty parameter per rejected ID.
    pub fn to_message(&self) -> Message {
        Message::new(
            msg::IDENTIFICATION_REJECTED,
            self.rejected.iter().map(|&id| Param::none(id)).collect(),
        )
    }

    /// Parses a 0x1D03 message. Data carried by the parameters, if any, is ignored.
    pub fn from_message(message: &Message) -> Result<Self, MessageError> {
        message.expect_id(msg::IDENTIFICATION_REJECTED)?;
        Ok(Self {
            rejected: message.params.iter().map(|param| param.id).collect(),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A small identification with every modelled parameter, kept short for byte checks.
    fn sample() -> IdentificationInformation {
        IdentificationInformation {
            name: "N".into(),
            model_identifier: "M".into(),
            manufacturer: "F".into(),
            serial_number: "S".into(),
            firmware_version: "1".into(),
            hardware_version: "2".into(),
            messages_sent: vec![0x5703, 0x4301],
            messages_received: vec![0x5702],
            power_providing_capability: PowerProvidingCapability::None,
            maximum_current_drawn_ma: 0,
            current_language: "en".into(),
            supported_languages: vec!["ko".into(), "en".into()],
            bluetooth_transport: Some(BluetoothTransportComponent {
                identifier: 0,
                name: "BT".into(),
                supports_iap2: true,
                mac_address: [0xB8, 0x27, 0xEB, 0x01, 0x02, 0x03],
            }),
            vehicle_information: Some(VehicleInformationComponent {
                identifier: 2,
                name: "V".into(),
                engine_types: vec![EngineType::Electric],
                display_name: Some("D".into()),
            }),
            wireless_carplay_transport: Some(WirelessCarPlayTransportComponent {
                identifier: 1,
                name: "W".into(),
                supports_iap2: true,
                supports_carplay: true,
            }),
            route_guidance_displays: vec![],
            product_plan_uid: Some("00000000".into()),
            other_params: vec![],
        }
    }

    #[test]
    fn encodes_exact_bytes_in_ascending_order() {
        let bytes = sample().to_message().unwrap().encode().unwrap();
        let expected = hex::decode(concat!(
            "404000b71d01",               // header, length 183
            "000600004e00",               // 0 name "N"
            "000600014d00",               // 1 model "M"
            "000600024600",               // 2 manufacturer "F"
            "000600035300",               // 3 serial "S"
            "000600043100",               // 4 firmware "1"
            "000600053200",               // 5 hardware "2"
            "0008000657034301",           // 6 sent
            "000600075702",               // 7 received
            "0005000800",                 // 8 power: none
            "000600090000",               // 9 current: 0 mA
            "0007000c656e00",             // 12 "en"
            "0007000d6b6f00",             // 13 "ko"
            "0007000d656e00",             // 13 "en"
            "001f0011",                   // 17 Bluetooth component
            "000600000000",               //   id 0
            "00070001425400",             //   name "BT"
            "00040002",                   //   iAP2
            "000a0003b827eb010203",       //   MAC
            "001b0014",                   // 20 vehicle information
            "000600000002",               //   id 2
            "000600015600",               //   name "V"
            "0005000202",                 //   electric
            "000600064400",               //   display name "D"
            "00180018",                   // 24 wireless CarPlay component
            "000600000001",               //   id 1
            "000600015700",               //   name "W"
            "00040002",                   //   iAP2
            "00040004",                   //   CarPlay
            "000d0022303030303030303000", // 34 product plan UID
        ))
        .unwrap();
        assert_eq!(bytes.as_ref(), expected.as_slice());
    }

    #[test]
    fn round_trips_and_keeps_unmodelled_params() {
        let mut info = sample();
        info.other_params = vec![Param::utf8(p::APP_MATCH_TEAM_ID, "TEAM")];
        let message = info.to_message().unwrap();
        let ids: Vec<u16> = message.params.iter().map(|param| param.id).collect();
        assert!(ids.is_sorted(), "{ids:?}");
        let decoded = Message::decode(&message.encode().unwrap()).unwrap();
        assert_eq!(IdentificationInformation::from_message(&decoded), Ok(info));
    }

    #[test]
    fn optional_components_may_be_absent() {
        let info = IdentificationInformation {
            bluetooth_transport: None,
            vehicle_information: None,
            wireless_carplay_transport: None,
            route_guidance_displays: vec![],
            product_plan_uid: None,
            ..sample()
        };
        let message = info.to_message().unwrap();
        assert!(message.params.iter().all(|param| param.id <= 13));
        assert_eq!(IdentificationInformation::from_message(&message), Ok(info));
    }

    #[test]
    fn parse_reports_missing_and_malformed_params() {
        let mut message = sample().to_message().unwrap();
        message
            .params
            .retain(|param| param.id != p::CURRENT_LANGUAGE);
        assert_eq!(
            IdentificationInformation::from_message(&message),
            Err(MessageError::MissingParam {
                message: 0x1D01,
                param: p::CURRENT_LANGUAGE
            })
        );
        let mut message = sample().to_message().unwrap();
        let bt = message
            .params
            .iter_mut()
            .find(|param| param.id == p::BLUETOOTH_TRANSPORT_COMPONENT)
            .unwrap();
        *bt = Param::group(
            p::BLUETOOTH_TRANSPORT_COMPONENT,
            &[
                Param::u16(0, 0),
                Param::utf8(1, "BT"),
                Param::blob(3, vec![1, 2, 3]),
            ],
        )
        .unwrap();
        assert!(matches!(
            IdentificationInformation::from_message(&message),
            Err(MessageError::BadParam { id: 17, .. })
        ));
        assert!(matches!(
            IdentificationInformation::from_message(&Message::new(0x1D00, vec![])),
            Err(MessageError::WrongMessage { .. })
        ));
    }

    #[test]
    fn route_guidance_display_component_bytes() {
        let component = RouteGuidanceDisplayComponent {
            identifier: 42,
            name: "RG".into(),
            max_current_road_name_length: Some(64),
            max_destination_name_length: None,
            max_after_maneuver_road_name_length: Some(64),
            max_maneuver_description_length: None,
            max_guidance_maneuver_storage_capacity: Some(8),
            max_lane_guidance_description_length: Some(64),
            max_lane_guidance_storage_capacity: Some(8),
        };
        let param = component.to_param().unwrap();
        assert_eq!(param.id, 30);
        assert_eq!(
            param.data.as_ref(),
            hex::decode(concat!(
                "00060000002a",   // 0 id 42
                "00070001524700", // 1 name "RG"
                "000600020040",   // 2 road name 64
                "000600040040",   // 4 after-maneuver road name 64
                "000600060008",   // 6 maneuvers 8
                "000600070040",   // 7 lane description 64
                "000600080008",   // 8 lane entries 8
            ))
            .unwrap()
        );
        assert_eq!(
            RouteGuidanceDisplayComponent::from_param(&param),
            Ok(component.clone())
        );
        let info = IdentificationInformation {
            route_guidance_displays: vec![component],
            ..sample()
        };
        let message = info.to_message().unwrap();
        let ids: Vec<u16> = message.params.iter().map(|param| param.id).collect();
        assert!(ids.is_sorted(), "{ids:?}");
        assert_eq!(IdentificationInformation::from_message(&message), Ok(info));
    }

    #[test]
    fn identification_rejected_lists_param_ids() {
        let rejected = IdentificationRejected {
            rejected: vec![p::VEHICLE_INFORMATION_COMPONENT, p::PRODUCT_PLAN_UID],
        };
        let bytes = rejected.to_message().encode().unwrap();
        assert_eq!(
            bytes.as_ref(),
            hex::decode("4040000e1d030004001400040022").unwrap()
        );
        assert_eq!(
            IdentificationRejected::from_message(&Message::decode(&bytes).unwrap()),
            Ok(rejected)
        );
        // Data-carrying parameters still name the rejected ID.
        let with_data = Message::new(0x1D03, vec![Param::u8(6, 1)]);
        assert_eq!(
            IdentificationRejected::from_message(&with_data).map(|r| r.rejected),
            Ok(vec![6])
        );
    }
}
