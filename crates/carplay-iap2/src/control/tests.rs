//! Round trips over every value of the control-session codecs: decode(encode(x)) == x.

use std::fmt::Debug;

use super::attributes::AttributeValue;
use super::calls::{
    CallDirection, CallService, CallStateUpdate, CallStatus, CommunicationsUpdate, DisconnectReason,
};
use super::identification::{EngineType, PowerProvidingCapability};
use super::now_playing::{
    MediaItemAttributes, NowPlayingUpdate, PlaybackAttributes, PlaybackStatus, RepeatMode,
    SetNowPlayingInformation, ShuffleMode,
};
use super::power::{BatteryChargingState, PowerUpdate};
use super::route_guidance::{
    DistanceUnits, DrivingSide, JunctionType, LaneGuidanceInformation, LaneInformation,
    ManeuverState, ManeuverType, RouteGuidanceManeuverUpdate, RouteGuidanceState,
    RouteGuidanceUpdate,
};
use super::wifi::{WifiInformationStatus, WifiSecurityType};
use super::{Message, Param};

/// Every byte decodes to a value that encodes back to that byte, as a parameter too.
fn attribute_enum<T: AttributeValue + Copy + PartialEq + Debug>(
    from_byte: fn(u8) -> T,
    to_byte: fn(T) -> u8,
) {
    for byte in 0..=u8::MAX {
        let value = from_byte(byte);
        assert_eq!(to_byte(value), byte, "{value:?}");
        let param = value.encode(7).unwrap();
        assert_eq!(param, Param::u8(7, byte));
        assert_eq!(T::decode(&param), Ok(value));
    }
}

/// Every byte round-trips, and each named value has the wire value its docs give.
fn byte_enum<T: Copy + PartialEq + Debug>(
    from_byte: fn(u8) -> T,
    to_byte: fn(T) -> u8,
    named: &[(T, u8)],
) {
    for byte in 0..=u8::MAX {
        assert_eq!(to_byte(from_byte(byte)), byte);
    }
    for &(value, byte) in named {
        assert_eq!(to_byte(value), byte, "{value:?}");
        assert_eq!(from_byte(byte), value);
    }
}

#[test]
fn one_byte_enums_round_trip_every_value() {
    attribute_enum(PlaybackStatus::from_byte, PlaybackStatus::to_byte);
    attribute_enum(ShuffleMode::from_byte, ShuffleMode::to_byte);
    attribute_enum(RepeatMode::from_byte, RepeatMode::to_byte);
    attribute_enum(RouteGuidanceState::from_byte, RouteGuidanceState::to_byte);
    attribute_enum(ManeuverState::from_byte, ManeuverState::to_byte);
    attribute_enum(DistanceUnits::from_byte, DistanceUnits::to_byte);
    attribute_enum(DrivingSide::from_byte, DrivingSide::to_byte);
    attribute_enum(JunctionType::from_byte, JunctionType::to_byte);
    attribute_enum(CallStatus::from_byte, CallStatus::to_byte);
    attribute_enum(CallDirection::from_byte, CallDirection::to_byte);
    attribute_enum(CallService::from_byte, CallService::to_byte);
    attribute_enum(DisconnectReason::from_byte, DisconnectReason::to_byte);
    attribute_enum(
        BatteryChargingState::from_byte,
        BatteryChargingState::to_byte,
    );
    attribute_enum(ManeuverType::from_byte, |maneuver| {
        maneuver
            .to_byte()
            .expect("every decoded maneuver has a wire value")
    });
}

#[test]
fn hand_written_byte_enums_agree_both_ways() {
    use ManeuverType as M;
    let mut maneuvers = vec![
        (M::Left, 1),
        (M::Right, 2),
        (M::Straight, 3),
        (M::UTurn, 4),
        (M::EnterRoundabout, 6),
        (M::ExitRoundabout, 7),
        (M::OffRamp, 8),
        (M::OnRamp, 9),
        (M::Arrive, 12),
        (M::KeepLeft, 13),
        (M::KeepRight, 14),
        (M::EnterFerry, 15),
        (M::ExitFerry, 16),
        (M::ChangeFerry, 17),
        (M::HighwayOffRampLeft, 22),
        (M::HighwayOffRampRight, 23),
        (M::SharpLeft, 47),
        (M::SharpRight, 48),
        (M::SlightLeft, 49),
        (M::SlightRight, 50),
        (M::ChangeHighway, 51),
        (M::ChangeHighwayLeft, 52),
        (M::ChangeHighwayRight, 53),
    ];
    maneuvers.extend((1..=19).map(|exit| (M::RoundaboutExit(exit), exit + 27)));
    maneuvers
        .extend([0, 5, 10, 11, 18, 19, 20, 21, 24, 25, 26, 27, 54, 255].map(|b| (M::Other(b), b)));
    byte_enum(
        M::from_byte,
        |maneuver| {
            maneuver
                .to_byte()
                .expect("named maneuvers have wire values")
        },
        &maneuvers,
    );
    byte_enum(
        PowerProvidingCapability::from_byte,
        PowerProvidingCapability::to_byte,
        &[
            (PowerProvidingCapability::None, 0),
            (PowerProvidingCapability::Reserved, 1),
            (PowerProvidingCapability::Advanced, 2),
            (PowerProvidingCapability::Other(3), 3),
        ],
    );
    byte_enum(
        EngineType::from_byte,
        EngineType::to_byte,
        &[
            (EngineType::Gasoline, 0),
            (EngineType::Diesel, 1),
            (EngineType::Electric, 2),
            (EngineType::Cng, 3),
            (EngineType::Other(4), 4),
        ],
    );
    byte_enum(
        WifiSecurityType::from_byte,
        WifiSecurityType::to_byte,
        &[
            (WifiSecurityType::None, 0),
            (WifiSecurityType::Wep, 1),
            (WifiSecurityType::WpaPersonal, 2),
            (WifiSecurityType::Other(3), 3),
        ],
    );
    byte_enum(
        WifiInformationStatus::from_byte,
        WifiInformationStatus::to_byte,
        &[
            (WifiInformationStatus::Success, 0),
            (WifiInformationStatus::UserDeclined, 1),
            (WifiInformationStatus::Unavailable, 2),
            (WifiInformationStatus::Other(3), 3),
        ],
    );
}

/// Encodes `message`, decodes it again, and checks the bytes re-encode unchanged.
fn wire(message: &Message) -> Message {
    let bytes = message.encode().unwrap();
    let decoded = Message::decode(&bytes).unwrap();
    assert_eq!(decoded.encode().unwrap(), bytes);
    decoded
}

#[test]
fn route_guidance_limits_bytes() {
    let update = RouteGuidanceUpdate {
        component_identifiers: Some(Vec::new()),
        current_road_name: Some(String::new()),
        estimated_time_of_arrival: Some(u64::MAX),
        distance_remaining: Some(u32::MAX),
        maneuver_count: Some(u16::MAX),
        destination_time_zone_offset_minutes: Some(i16::MIN),
        ..RouteGuidanceUpdate::default()
    };
    let bytes = update.to_message().unwrap().encode().unwrap();
    assert_eq!(
        bytes.as_ref(),
        hex::decode(concat!(
            "4040002f5201",             // header, length 47
            "00040000",                 // 0 no components
            "0005000300",               // 3 ""
            "000c0005ffffffffffffffff", // 5 ETA u64::MAX
            "00080007ffffffff",         // 7 u32::MAX m
            "0006000effff",             // 14 u16::MAX maneuvers
            "000600158000",             // 21 i16::MIN min
        ))
        .unwrap()
    );
    assert_eq!(
        RouteGuidanceUpdate::from_message(&Message::decode(&bytes).unwrap()),
        Ok(update)
    );
}

#[test]
fn every_attribute_round_trips_at_its_limits() {
    let now_playing = NowPlayingUpdate {
        media_item: Some(MediaItemAttributes {
            persistent_identifier: Some(u64::MAX),
            title: Some(String::new()),
            media_type: Some(u32::MAX),
            rating: Some(u8::MAX),
            duration_ms: Some(0),
            album_persistent_identifier: Some(0),
            album_title: Some("Album".into()),
            album_track_number: Some(u16::MAX),
            album_track_count: Some(0),
            album_disc_number: Some(1),
            album_disc_count: Some(u16::MAX),
            artist_persistent_identifier: Some(1),
            artist: Some("Artist".into()),
            album_artist_persistent_identifier: Some(u64::MAX - 1),
            album_artist: Some("Ä".into()),
            genre_persistent_identifier: Some(2),
            genre: Some("G".into()),
            composer_persistent_identifier: Some(3),
            composer: Some("C".into()),
            is_part_of_compilation: Some(false),
            is_like_supported: Some(true),
            is_ban_supported: Some(false),
            is_liked: Some(true),
            is_banned: Some(false),
            is_resident_on_device: Some(true),
            artwork_file_transfer_identifier: Some(u8::MAX),
            chapter_count: Some(u16::MAX),
            other: Vec::new(),
        }),
        playback: Some(PlaybackAttributes {
            status: Some(PlaybackStatus::Other(u8::MAX)),
            elapsed_time_ms: Some(u32::MAX),
            queue_index: Some(0),
            queue_count: Some(u32::MAX),
            queue_chapter_index: Some(1),
            shuffle_mode: Some(ShuffleMode::Albums),
            repeat_mode: Some(RepeatMode::One),
            app_name: Some("Music".into()),
            media_library_unique_identifier: Some(String::new()),
            apple_music_radio_ad: Some(false),
            apple_music_radio_station_name: Some("Radio".into()),
            playback_speed: Some(u16::MAX),
            set_elapsed_time_available: Some(true),
            queue_list_available: Some(false),
            queue_list_transfer_identifier: Some(0),
            app_bundle_identifier: Some("com.example".into()),
            queue_list_content_transfer: Some(true),
            other: Vec::new(),
        }),
        other: vec![Param::blob(2, vec![0xAB])],
    };
    assert_eq!(
        NowPlayingUpdate::from_message(&wire(&now_playing.to_message().unwrap())),
        Ok(now_playing)
    );
    // Empty groups survive as present but empty.
    let empty_groups = NowPlayingUpdate {
        media_item: Some(MediaItemAttributes::default()),
        playback: Some(PlaybackAttributes::default()),
        other: Vec::new(),
    };
    assert_eq!(
        NowPlayingUpdate::from_message(&wire(&empty_groups.to_message().unwrap())),
        Ok(empty_groups)
    );

    let seek = SetNowPlayingInformation {
        elapsed_time_ms: Some(u32::MAX),
        playback_queue_index: Some(0),
        other: Vec::new(),
    };
    assert_eq!(
        SetNowPlayingInformation::from_message(&wire(&seek.to_message().unwrap())),
        Ok(seek)
    );

    let route = RouteGuidanceUpdate {
        component_identifiers: Some(vec![0, u16::MAX]),
        state: Some(RouteGuidanceState::Arrived),
        maneuver_state: Some(ManeuverState::Execute),
        current_road_name: Some("Main St".into()),
        destination_name: Some(String::new()),
        estimated_time_of_arrival: Some(0),
        time_remaining_to_destination: Some(u64::MAX),
        distance_remaining: Some(0),
        distance_remaining_display: Some("0".into()),
        distance_remaining_units: Some(DistanceUnits::Feet),
        distance_to_next_maneuver: Some(u32::MAX),
        distance_to_next_maneuver_display: Some(String::new()),
        distance_to_next_maneuver_units: Some(DistanceUnits::Other(9)),
        current_maneuver_list: Some(Vec::new()),
        maneuver_count: Some(0),
        visible_in_app: Some(false),
        lane_guidance_index: Some(u16::MAX),
        lane_guidance_total_count: Some(0),
        lane_guidance_showing: Some(true),
        source_name: Some("Maps".into()),
        source_supports_route_guidance: Some(true),
        destination_time_zone_offset_minutes: Some(i16::MAX),
        other: Vec::new(),
    };
    assert_eq!(
        RouteGuidanceUpdate::from_message(&wire(&route.to_message().unwrap())),
        Ok(route)
    );

    let maneuver = RouteGuidanceManeuverUpdate {
        component_identifiers: Some(vec![3]),
        index: Some(u16::MAX),
        description: Some(String::new()),
        maneuver_type: Some(ManeuverType::RoundaboutExit(19)),
        after_maneuver_road_name: Some("Ring".into()),
        distance_between_maneuver: Some(u32::MAX),
        distance_between_maneuver_display: Some("1".into()),
        distance_between_maneuver_units: Some(DistanceUnits::Yards),
        driving_side: Some(DrivingSide::LeftHand),
        junction_type: Some(JunctionType::Roundabout),
        junction_element_angles: vec![i16::MIN, 0, i16::MAX],
        junction_element_exit_angle: Some(i16::MIN),
        linked_lane_guidance_information: Some(u16::MAX),
        exit_info: Some("Exit 4".into()),
        other: Vec::new(),
    };
    assert_eq!(
        RouteGuidanceManeuverUpdate::from_message(&wire(&maneuver.to_message().unwrap())),
        Ok(maneuver)
    );

    let lanes = LaneGuidanceInformation {
        component_identifiers: Some(vec![3]),
        index: Some(0),
        lanes: vec![
            LaneInformation::default(),
            LaneInformation {
                position: Some(u16::MAX),
                status: Some(u8::MAX),
                directions: vec![i16::MIN, i16::MAX],
                highlight_direction: Some(0),
                other: Vec::new(),
            },
        ],
        description: Some("Use the right lane".into()),
        other: Vec::new(),
    };
    assert_eq!(
        LaneGuidanceInformation::from_message(&wire(&lanes.to_message().unwrap())),
        Ok(lanes)
    );

    let call = CallStateUpdate {
        remote_id: Some(String::new()),
        display_name: Some("Alex".into()),
        status: Some(CallStatus::Disconnecting),
        direction: Some(CallDirection::Outgoing),
        call_uuid: Some("C-1".into()),
        address_book_id: Some("A".into()),
        label: Some("mobile".into()),
        service: Some(CallService::FaceTimeVideo),
        is_conferenced: Some(true),
        conference_group: Some(u8::MAX),
        disconnect_reason: Some(DisconnectReason::Failed),
        start_timestamp: Some(u64::MAX),
        other: Vec::new(),
    };
    assert_eq!(
        CallStateUpdate::from_message(&wire(&call.to_message().unwrap())),
        Ok(call)
    );

    let communications = CommunicationsUpdate {
        signal_strength: Some(u8::MAX),
        registration_status: Some(0),
        airplane_mode_status: Some(true),
        carrier_name: Some(String::new()),
        cellular_supported: Some(false),
        telephony_enabled: Some(true),
        facetime_audio_enabled: Some(true),
        facetime_video_enabled: Some(false),
        mute_status: Some(true),
        current_call_count: Some(u8::MAX),
        new_voicemail_count: Some(0),
        initiate_call_available: Some(false),
        end_and_accept_available: Some(true),
        hold_and_accept_available: Some(true),
        swap_available: Some(true),
        merge_available: Some(true),
        hold_available: Some(true),
        other: Vec::new(),
    };
    assert_eq!(
        CommunicationsUpdate::from_message(&wire(&communications.to_message().unwrap())),
        Ok(communications)
    );

    let power = PowerUpdate {
        maximum_current_drawn_from_accessory: Some(u16::MAX),
        device_battery_will_charge_if_power_is_present: Some(true),
        accessory_power_mode: Some(u8::MAX),
        is_external_charger_connected: Some(true),
        battery_charging_state: Some(BatteryChargingState::Charged),
        battery_charge_level: Some(0),
        other: Vec::new(),
    };
    assert_eq!(
        PowerUpdate::from_message(&wire(&power.to_message().unwrap())),
        Ok(power)
    );
}
