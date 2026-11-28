//! The iAP2 control session: message framing, stream reassembly, identifiers, and typed
//! builders/parsers for the messages the wireless CarPlay bootstrap uses and for the
//! metadata the device pushes afterwards (Now Playing, route guidance, calls, power).

pub(crate) mod attributes;
pub mod authentication;
pub mod calls;
pub mod carplay;
pub mod identification;
pub mod ids;
mod message;
pub mod notifications;
pub mod now_playing;
pub mod power;
pub mod route_guidance;
mod stream;
pub mod subscription;
pub mod wifi;

pub use message::{
    MESSAGE_HEADER_LEN, Message, MessageError, PARAM_HEADER_LEN, Param, START_OF_MESSAGE,
};
pub use stream::{Reassembler, split_for_link};

#[cfg(test)]
mod tests;

#[cfg(all(test, feature = "serde"))]
mod serde_tests {
    use super::Param;
    use super::now_playing::{
        MediaItemAttributes, NowPlayingUpdate, PlaybackAttributes, PlaybackStatus, ShuffleMode,
    };
    use super::power::{BatteryChargingState, PowerUpdate};
    use super::route_guidance::{
        DistanceUnits, ManeuverType, RouteGuidanceManeuverUpdate, RouteGuidanceState,
        RouteGuidanceUpdate,
    };
    use crate::file_transfer::{FileType, TransferFailure};

    fn to_value<T: serde::Serialize>(value: &T) -> toml::Value {
        toml::Value::try_from(value).unwrap()
    }

    #[test]
    fn metadata_serializes_with_camel_case_names_and_readable_enums() {
        let update = NowPlayingUpdate {
            media_item: Some(MediaItemAttributes {
                title: Some("Song".into()),
                duration_ms: Some(215_000),
                artwork_file_transfer_identifier: Some(7),
                ..MediaItemAttributes::default()
            }),
            playback: Some(PlaybackAttributes {
                status: Some(PlaybackStatus::Playing),
                shuffle_mode: Some(ShuffleMode::Other(9)),
                ..PlaybackAttributes::default()
            }),
            other: vec![Param::blob(40, vec![0x01, 0xAB])],
        };
        let expected: toml::Value = toml::from_str(
            r#"
            mediaItem = { title = "Song", durationMs = 215000, artworkFileTransferIdentifier = 7 }
            playback = { status = "playing", shuffleMode = { other = 9 } }
            other = [{ id = 40, data = "01ab" }]
            "#,
        )
        .unwrap();
        assert_eq!(to_value(&update), expected, "absent attributes left out");
    }

    #[test]
    fn route_guidance_enums_serialize_as_strings() {
        let route = RouteGuidanceUpdate {
            component_identifiers: Some(vec![3]),
            state: Some(RouteGuidanceState::Rerouting),
            distance_remaining_units: Some(DistanceUnits::Kilometers),
            ..RouteGuidanceUpdate::default()
        };
        let expected: toml::Value = toml::from_str(
            r#"
            componentIdentifiers = [3]
            state = "rerouting"
            distanceRemainingUnits = "kilometers"
            "#,
        )
        .unwrap();
        assert_eq!(to_value(&route), expected);

        let maneuver = RouteGuidanceManeuverUpdate {
            maneuver_type: Some(ManeuverType::RoundaboutExit(2)),
            junction_element_angles: vec![-90, 90],
            ..RouteGuidanceManeuverUpdate::default()
        };
        let expected: toml::Value = toml::from_str(
            r"
            maneuverType = { roundaboutExit = 2 }
            junctionElementAngles = [-90, 90]
            ",
        )
        .unwrap();
        assert_eq!(to_value(&maneuver), expected);
        assert_eq!(
            to_value(&RouteGuidanceManeuverUpdate {
                maneuver_type: Some(ManeuverType::KeepLeft),
                ..RouteGuidanceManeuverUpdate::default()
            })
            .get("maneuverType"),
            Some(&toml::Value::String("keepLeft".into()))
        );
    }

    #[test]
    fn power_charging_state_serializes_as_a_string() {
        let power = PowerUpdate {
            battery_charging_state: Some(BatteryChargingState::Charging),
            battery_charge_level: Some(87),
            ..PowerUpdate::default()
        };
        let expected: toml::Value = toml::from_str(
            r#"
            batteryChargingState = "charging"
            batteryChargeLevel = 87
            "#,
        )
        .unwrap();
        assert_eq!(to_value(&power), expected);
    }

    #[test]
    fn file_transfer_types_serialize() {
        #[derive(serde::Serialize)]
        struct Wrapper {
            file_type: FileType,
            failure: TransferFailure,
        }
        let expected: toml::Value = toml::from_str(
            r#"
            file_type = "nowPlayingArtwork"
            failure = { sizeMismatch = { declared = 10, received = 4 } }
            "#,
        )
        .unwrap();
        assert_eq!(
            to_value(&Wrapper {
                file_type: FileType::NowPlayingArtwork,
                failure: TransferFailure::SizeMismatch {
                    declared: 10,
                    received: 4,
                },
            }),
            expected
        );
    }
}
