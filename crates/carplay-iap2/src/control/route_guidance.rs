//! Route guidance: StartRouteGuidanceUpdates (0x5200), RouteGuidanceUpdate (0x5201),
//! RouteGuidanceManeuverUpdate (0x5202), StopRouteGuidanceUpdates (0x5203) and
//! LaneGuidanceInformation (0x5204).
//!
//! The accessory declares a RouteGuidanceDisplayComponent in identification (0x1D01
//! parameter 30) and names its identifier in 0x5200. The device then sends 0x5202 once per
//! maneuver (keyed by [`RouteGuidanceManeuverUpdate::index`]), 0x5204 once per lane guidance
//! entry (keyed by [`LaneGuidanceInformation::index`]), and 0x5201 whenever the route state
//! changes, carrying **only the changed attributes**: keep a [`RouteGuidanceUpdate`] as the
//! current state and [`merge`](RouteGuidanceUpdate::merge) each update into it.
//! [`RouteGuidanceUpdate::current_maneuver_list`] names the maneuvers to show.

use super::attributes::{AttributeValue, attribute_message, attributes, wire_enum};
use super::ids::{
    lane_guidance as lg, msg, route_guidance as rg, route_guidance_maneuver as rgm,
    start_route_guidance as start,
};
use super::{Message, MessageError, Param};

wire_enum! {
    /// RouteGuidanceState (0x5201 parameter 1).
    pub enum RouteGuidanceState {
        /// 0: no route set.
        NoRoute = 0,
        /// 1: guidance active.
        Active = 1,
        /// 2: arrived.
        Arrived = 2,
        /// 5: rerouting.
        Rerouting = 5,
    }
}

wire_enum! {
    /// ManeuverState (0x5201 parameter 2).
    pub enum ManeuverState {
        /// 0: keep going.
        Continue = 0,
        /// 2: the maneuver is coming up.
        Prepare = 2,
        /// 3: make the maneuver now.
        Execute = 3,
    }
}

wire_enum! {
    /// Units of a distance's display string (0x5201 parameters 9 and 12, 0x5202 parameter 7).
    pub enum DistanceUnits {
        /// 0.
        Kilometers = 0,
        /// 1.
        Miles = 1,
        /// 2.
        Meters = 2,
        /// 3.
        Yards = 3,
        /// 4.
        Feet = 4,
    }
}

wire_enum! {
    /// DrivingSide (0x5202 parameter 8).
    pub enum DrivingSide {
        /// 0: right-hand traffic.
        RightHand = 0,
        /// 1: left-hand traffic.
        LeftHand = 1,
    }
}

wire_enum! {
    /// JunctionType (0x5202 parameter 9).
    pub enum JunctionType {
        /// 0.
        Intersection = 0,
        /// 1.
        Roundabout = 1,
    }
}

/// ManeuverType (0x5202 parameter 3). Names come from one source; values without a name are
/// kept as [`ManeuverType::Other`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[cfg_attr(
    feature = "serde",
    derive(serde::Serialize),
    serde(rename_all = "camelCase")
)]
pub enum ManeuverType {
    /// 1.
    Left,
    /// 2.
    Right,
    /// 3.
    Straight,
    /// 4.
    UTurn,
    /// 6.
    EnterRoundabout,
    /// 7.
    ExitRoundabout,
    /// 8.
    OffRamp,
    /// 9.
    OnRamp,
    /// 12: arrive at the destination.
    Arrive,
    /// 13.
    KeepLeft,
    /// 14.
    KeepRight,
    /// 15.
    EnterFerry,
    /// 16.
    ExitFerry,
    /// 17.
    ChangeFerry,
    /// 22.
    HighwayOffRampLeft,
    /// 23.
    HighwayOffRampRight,
    /// 28-46: take exit 1-19 of a roundabout (carries the exit number). Other exit numbers
    /// have no wire value: [`ManeuverType::to_byte`] gives `None` and encoding fails.
    RoundaboutExit(u8),
    /// 47.
    SharpLeft,
    /// 48.
    SharpRight,
    /// 49.
    SlightLeft,
    /// 50.
    SlightRight,
    /// 51.
    ChangeHighway,
    /// 52.
    ChangeHighwayLeft,
    /// 53.
    ChangeHighwayRight,
    /// A value no source names.
    Other(u8),
}

/// First wire value of [`ManeuverType::RoundaboutExit`] (exit 1).
const ROUNDABOUT_EXIT_1: u8 = 28;
/// Last wire value of [`ManeuverType::RoundaboutExit`] (exit 19).
const ROUNDABOUT_EXIT_19: u8 = 46;
/// Highest exit number [`ManeuverType::RoundaboutExit`] has a wire value for.
const MAX_ROUNDABOUT_EXIT: u8 = ROUNDABOUT_EXIT_19 - ROUNDABOUT_EXIT_1 + 1;

impl ManeuverType {
    /// Wire value, or `None` for a [`RoundaboutExit`](Self::RoundaboutExit) outside 1-19,
    /// which has none.
    pub const fn to_byte(self) -> Option<u8> {
        Some(match self {
            Self::Left => 1,
            Self::Right => 2,
            Self::Straight => 3,
            Self::UTurn => 4,
            Self::EnterRoundabout => 6,
            Self::ExitRoundabout => 7,
            Self::OffRamp => 8,
            Self::OnRamp => 9,
            Self::Arrive => 12,
            Self::KeepLeft => 13,
            Self::KeepRight => 14,
            Self::EnterFerry => 15,
            Self::ExitFerry => 16,
            Self::ChangeFerry => 17,
            Self::HighwayOffRampLeft => 22,
            Self::HighwayOffRampRight => 23,
            Self::RoundaboutExit(exit @ 1..=MAX_ROUNDABOUT_EXIT) => ROUNDABOUT_EXIT_1 - 1 + exit,
            Self::RoundaboutExit(_) => return None,
            Self::SharpLeft => 47,
            Self::SharpRight => 48,
            Self::SlightLeft => 49,
            Self::SlightRight => 50,
            Self::ChangeHighway => 51,
            Self::ChangeHighwayLeft => 52,
            Self::ChangeHighwayRight => 53,
            Self::Other(value) => value,
        })
    }

    /// Parses a wire value.
    pub const fn from_byte(value: u8) -> Self {
        match value {
            1 => Self::Left,
            2 => Self::Right,
            3 => Self::Straight,
            4 => Self::UTurn,
            6 => Self::EnterRoundabout,
            7 => Self::ExitRoundabout,
            8 => Self::OffRamp,
            9 => Self::OnRamp,
            12 => Self::Arrive,
            13 => Self::KeepLeft,
            14 => Self::KeepRight,
            15 => Self::EnterFerry,
            16 => Self::ExitFerry,
            17 => Self::ChangeFerry,
            22 => Self::HighwayOffRampLeft,
            23 => Self::HighwayOffRampRight,
            ROUNDABOUT_EXIT_1..=ROUNDABOUT_EXIT_19 => {
                Self::RoundaboutExit(value - (ROUNDABOUT_EXIT_1 - 1))
            }
            47 => Self::SharpLeft,
            48 => Self::SharpRight,
            49 => Self::SlightLeft,
            50 => Self::SlightRight,
            51 => Self::ChangeHighway,
            52 => Self::ChangeHighwayLeft,
            53 => Self::ChangeHighwayRight,
            other => Self::Other(other),
        }
    }
}

impl AttributeValue for ManeuverType {
    fn decode(param: &Param) -> Result<Self, MessageError> {
        param.as_u8().map(Self::from_byte)
    }

    fn encode(&self, id: u16) -> Result<Param, MessageError> {
        self.to_byte()
            .map(|value| Param::u8(id, value))
            .ok_or(MessageError::BadParam {
                id,
                reason: "roundabout exit outside 1-19",
            })
    }
}

attributes! {
    /// RouteGuidanceUpdate (0x5201): the changed route attributes. Keep one as the current
    /// state and [`merge`](RouteGuidanceUpdate::merge) every update into it.
    pub struct RouteGuidanceUpdate {
        /// 0: the display components this update is for.
        rg::COMPONENT_IDENTIFIERS => component_identifiers: Option<Vec<u16>>,
        /// 1.
        rg::STATE => state: Option<RouteGuidanceState>,
        /// 2.
        rg::MANEUVER_STATE => maneuver_state: Option<ManeuverState>,
        /// 3.
        rg::CURRENT_ROAD_NAME => current_road_name: Option<String>,
        /// 4.
        rg::DESTINATION_NAME => destination_name: Option<String>,
        /// 5: estimated time of arrival, seconds since 1970-01-01 UTC.
        rg::ESTIMATED_TIME_OF_ARRIVAL => estimated_time_of_arrival: Option<u64>,
        /// 6: seconds.
        rg::TIME_REMAINING_TO_DESTINATION => time_remaining_to_destination: Option<u64>,
        /// 7: metres.
        rg::DISTANCE_REMAINING => distance_remaining: Option<u32>,
        /// 8: the distance as the app shows it, e.g. "12".
        rg::DISTANCE_REMAINING_DISPLAY => distance_remaining_display: Option<String>,
        /// 9: units of the display string.
        rg::DISTANCE_REMAINING_UNITS => distance_remaining_units: Option<DistanceUnits>,
        /// 10: metres.
        rg::DISTANCE_TO_NEXT_MANEUVER => distance_to_next_maneuver: Option<u32>,
        /// 11.
        rg::DISTANCE_TO_NEXT_MANEUVER_DISPLAY => distance_to_next_maneuver_display: Option<String>,
        /// 12.
        rg::DISTANCE_TO_NEXT_MANEUVER_UNITS => distance_to_next_maneuver_units: Option<DistanceUnits>,
        /// 13: indexes of the maneuvers to show now (may be sent empty briefly).
        rg::CURRENT_MANEUVER_LIST => current_maneuver_list: Option<Vec<u16>>,
        /// 14: maneuvers on the route.
        rg::MANEUVER_COUNT => maneuver_count: Option<u16>,
        /// 15.
        rg::VISIBLE_IN_APP => visible_in_app: Option<bool>,
        /// 16.
        rg::LANE_GUIDANCE_INDEX => lane_guidance_index: Option<u16>,
        /// 17.
        rg::LANE_GUIDANCE_TOTAL_COUNT => lane_guidance_total_count: Option<u16>,
        /// 18.
        rg::LANE_GUIDANCE_SHOWING => lane_guidance_showing: Option<bool>,
        /// 19: the navigation app.
        rg::SOURCE_NAME => source_name: Option<String>,
        /// 20.
        rg::SOURCE_SUPPORTS_ROUTE_GUIDANCE => source_supports_route_guidance: Option<bool>,
        /// 21: minutes.
        rg::DESTINATION_TIME_ZONE_OFFSET_MINUTES => destination_time_zone_offset_minutes: Option<i16>,
    }
}

attribute_message!(RouteGuidanceUpdate, msg::ROUTE_GUIDANCE_UPDATE, "0x5201");

attributes! {
    /// RouteGuidanceManeuverUpdate (0x5202): one maneuver, keyed by
    /// [`index`](RouteGuidanceManeuverUpdate::index). Merge updates with the same index.
    pub struct RouteGuidanceManeuverUpdate {
        /// 0: the display components this maneuver is for.
        rgm::COMPONENT_IDENTIFIERS => component_identifiers: Option<Vec<u16>>,
        /// 1.
        rgm::INDEX => index: Option<u16>,
        /// 2: e.g. "Turn right onto Main Street".
        rgm::DESCRIPTION => description: Option<String>,
        /// 3.
        rgm::MANEUVER_TYPE => maneuver_type: Option<ManeuverType>,
        /// 4.
        rgm::AFTER_MANEUVER_ROAD_NAME => after_maneuver_road_name: Option<String>,
        /// 5: metres from the previous maneuver.
        rgm::DISTANCE_BETWEEN_MANEUVER => distance_between_maneuver: Option<u32>,
        /// 6.
        rgm::DISTANCE_BETWEEN_MANEUVER_DISPLAY => distance_between_maneuver_display: Option<String>,
        /// 7.
        rgm::DISTANCE_BETWEEN_MANEUVER_UNITS => distance_between_maneuver_units: Option<DistanceUnits>,
        /// 8.
        rgm::DRIVING_SIDE => driving_side: Option<DrivingSide>,
        /// 9.
        rgm::JUNCTION_TYPE => junction_type: Option<JunctionType>,
        /// 10: angles of the junction's roads, degrees (one parameter each).
        rgm::JUNCTION_ELEMENT_ANGLE => junction_element_angles: Vec<i16>,
        /// 11: the exit to take, degrees.
        rgm::JUNCTION_ELEMENT_EXIT_ANGLE => junction_element_exit_angle: Option<i16>,
        /// 12: the [`LaneGuidanceInformation::index`] that belongs to this maneuver.
        rgm::LINKED_LANE_GUIDANCE_INFORMATION => linked_lane_guidance_information: Option<u16>,
        /// 13.
        rgm::EXIT_INFO => exit_info: Option<String>,
    }
}

attribute_message!(
    RouteGuidanceManeuverUpdate,
    msg::ROUTE_GUIDANCE_MANEUVER_UPDATE,
    "0x5202"
);

attributes! {
    /// One lane of a [`LaneGuidanceInformation`] (0x5204 parameter 2).
    pub struct LaneInformation {
        /// 0: position, counted from the left.
        lg::lane::POSITION => position: Option<u16>,
        /// 1: 2 marks the recommended lane, 0 the others (the only values seen).
        lg::lane::STATUS => status: Option<u8>,
        /// 2: directions the lane allows, degrees (0 straight, negative left).
        lg::lane::DIRECTION => directions: Vec<i16>,
        /// 3: the direction to highlight, degrees.
        lg::lane::HIGHLIGHT_DIRECTION => highlight_direction: Option<i16>,
    }
}

attributes! {
    /// LaneGuidanceInformation (0x5204): the lanes at one junction, keyed by
    /// [`index`](LaneGuidanceInformation::index).
    pub struct LaneGuidanceInformation {
        /// 0: the display components this entry is for.
        lg::COMPONENT_IDENTIFIERS => component_identifiers: Option<Vec<u16>>,
        /// 1.
        lg::INDEX => index: Option<u16>,
        /// 2: lanes, left to right.
        lg::LANE_INFORMATION => lanes: Vec<LaneInformation>,
        /// 3.
        lg::DESCRIPTION => description: Option<String>,
    }
}

attribute_message!(
    LaneGuidanceInformation,
    msg::LANE_GUIDANCE_INFORMATION,
    "0x5204"
);

/// StartRouteGuidanceUpdates (0x5200).
#[derive(Debug, Clone, PartialEq, Eq)]
#[expect(
    clippy::struct_excessive_bools,
    reason = "one flag per optional request parameter, as on the wire"
)]
pub struct StartRouteGuidanceUpdates {
    /// Route guidance display components (0x1D01 parameter 30) to send guidance for, one
    /// parameter 0 each.
    pub component_identifiers: Vec<u16>,
    /// Parameter 1: report the source app's name.
    pub source_name: bool,
    /// Parameter 2: report whether the source supports route guidance.
    pub source_supports_route_guidance: bool,
    /// Parameter 3: the accessory shows exit information.
    pub supports_exit_info: bool,
    /// Parameter 4: report the destination's time-zone offset.
    pub destination_time_zone_offset: bool,
}

impl StartRouteGuidanceUpdates {
    /// Guidance for one component, every optional attribute requested.
    pub fn for_component(identifier: u16) -> Self {
        Self {
            component_identifiers: vec![identifier],
            source_name: true,
            source_supports_route_guidance: true,
            supports_exit_info: true,
            destination_time_zone_offset: true,
        }
    }

    /// Builds the 0x5200 message.
    pub fn to_message(&self) -> Message {
        let mut params: Vec<Param> = self
            .component_identifiers
            .iter()
            .map(|&id| Param::u16(start::COMPONENT_IDENTIFIER, id))
            .collect();
        for (requested, id) in [
            (self.source_name, start::SOURCE_NAME),
            (
                self.source_supports_route_guidance,
                start::SOURCE_SUPPORTS_ROUTE_GUIDANCE,
            ),
            (self.supports_exit_info, start::SUPPORTS_EXIT_INFO),
            (
                self.destination_time_zone_offset,
                start::DESTINATION_TIME_ZONE_OFFSET,
            ),
        ] {
            if requested {
                params.push(Param::none(id));
            }
        }
        Message::new(msg::START_ROUTE_GUIDANCE_UPDATES, params)
    }

    /// Parses a 0x5200 message. Component identifiers may also arrive as one list.
    pub fn from_message(message: &Message) -> Result<Self, MessageError> {
        message.expect_id(msg::START_ROUTE_GUIDANCE_UPDATES)?;
        let mut component_identifiers = Vec::new();
        for param in message.params_with_id(start::COMPONENT_IDENTIFIER) {
            component_identifiers.extend(param.as_u16_list()?);
        }
        let flag = |id| message.param(id).is_some();
        Ok(Self {
            component_identifiers,
            source_name: flag(start::SOURCE_NAME),
            source_supports_route_guidance: flag(start::SOURCE_SUPPORTS_ROUTE_GUIDANCE),
            supports_exit_info: flag(start::SUPPORTS_EXIT_INFO),
            destination_time_zone_offset: flag(start::DESTINATION_TIME_ZONE_OFFSET),
        })
    }
}

/// StopRouteGuidanceUpdates (0x5203).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StopRouteGuidanceUpdates {
    /// Components to stop guidance for, one parameter 0 each.
    pub component_identifiers: Vec<u16>,
}

impl StopRouteGuidanceUpdates {
    /// Builds the 0x5203 message.
    pub fn to_message(&self) -> Message {
        Message::new(
            msg::STOP_ROUTE_GUIDANCE_UPDATES,
            self.component_identifiers
                .iter()
                .map(|&id| Param::u16(start::COMPONENT_IDENTIFIER, id))
                .collect(),
        )
    }

    /// Parses a 0x5203 message.
    pub fn from_message(message: &Message) -> Result<Self, MessageError> {
        message.expect_id(msg::STOP_ROUTE_GUIDANCE_UPDATES)?;
        let mut component_identifiers = Vec::new();
        for param in message.params_with_id(start::COMPONENT_IDENTIFIER) {
            component_identifiers.extend(param.as_u16_list()?);
        }
        Ok(Self {
            component_identifiers,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn start_request_bytes() {
        // A request for component 42 with parameters 1 and 2
        // (payload 00 06 00 00 00 2a 00 04 00 01 00 04 00 02 after the header).
        let bytes = hex::decode(concat!(
            "404000145200",
            "00060000002a", // 0 component 42
            "00040001",     // 1 source name
            "00040002",     // 2 source supports route guidance
        ))
        .unwrap();
        let start = StartRouteGuidanceUpdates {
            component_identifiers: vec![42],
            source_name: true,
            source_supports_route_guidance: true,
            supports_exit_info: false,
            destination_time_zone_offset: false,
        };
        assert_eq!(
            start.to_message().encode().unwrap().as_ref(),
            bytes.as_slice()
        );
        assert_eq!(
            StartRouteGuidanceUpdates::from_message(&Message::decode(&bytes).unwrap()),
            Ok(start)
        );
    }

    #[test]
    fn start_and_stop_for_one_component() {
        let start = StartRouteGuidanceUpdates::for_component(3).to_message();
        assert_eq!(
            start.encode().unwrap().as_ref(),
            hex::decode(concat!(
                "4040001c5200",
                "000600000003",
                "00040001",
                "00040002",
                "00040003",
                "00040004",
            ))
            .unwrap()
        );
        let stop = StopRouteGuidanceUpdates {
            component_identifiers: vec![3],
        };
        let bytes = stop.to_message().encode().unwrap();
        assert_eq!(
            bytes.as_ref(),
            hex::decode("4040000c5203000600000003").unwrap()
        );
        assert_eq!(
            StopRouteGuidanceUpdates::from_message(&Message::decode(&bytes).unwrap()),
            Ok(stop)
        );
    }

    fn route() -> RouteGuidanceUpdate {
        RouteGuidanceUpdate {
            component_identifiers: Some(vec![3]),
            state: Some(RouteGuidanceState::Active),
            maneuver_state: Some(ManeuverState::Prepare),
            current_road_name: Some("Main St".into()),
            destination_name: Some("Home".into()),
            estimated_time_of_arrival: Some(1_700_000_600),
            time_remaining_to_destination: Some(600),
            distance_remaining: Some(12_400),
            distance_remaining_display: Some("12.4".into()),
            distance_remaining_units: Some(DistanceUnits::Kilometers),
            distance_to_next_maneuver: Some(350),
            distance_to_next_maneuver_display: Some("350".into()),
            distance_to_next_maneuver_units: Some(DistanceUnits::Meters),
            current_maneuver_list: Some(vec![0, 1]),
            maneuver_count: Some(5),
            visible_in_app: Some(true),
            source_name: Some("Maps".into()),
            destination_time_zone_offset_minutes: Some(-300),
            ..RouteGuidanceUpdate::default()
        }
    }

    #[test]
    fn route_update_bytes() {
        let update = route();
        let bytes = update.to_message().unwrap().encode().unwrap();
        assert_eq!(
            bytes.as_ref(),
            hex::decode(concat!(
                "404000905201",
                "000600000003",             // 0 component 3
                "0005000101",               // 1 active
                "0005000202",               // 2 prepare
                "000c00034d61696e20537400", // 3 "Main St"
                "00090004486f6d6500",       // 4 "Home"
                "000c0005000000006553f358", // 5 ETA
                "000c00060000000000000258", // 6 600 s
                "0008000700003070",         // 7 12400 m
                "0009000831322e3400",       // 8 "12.4"
                "0005000900",               // 9 km
                "0008000a0000015e",         // 10 350 m
                "0008000b33353000",         // 11 "350"
                "0005000c02",               // 12 m
                "0008000d00000001",         // 13 maneuvers 0, 1
                "0006000e0005",             // 14 five maneuvers
                "0005000f01",               // 15 visible
                "000900134d61707300",       // 19 "Maps"
                "00060015fed4",             // 21 -300 min
            ))
            .unwrap()
        );
        assert_eq!(
            RouteGuidanceUpdate::from_message(&Message::decode(&bytes).unwrap()),
            Ok(update)
        );
    }

    #[test]
    fn route_updates_merge_and_lists_may_empty() {
        let mut state = route();
        let update = RouteGuidanceUpdate {
            distance_to_next_maneuver: Some(90),
            current_maneuver_list: Some(Vec::new()),
            ..RouteGuidanceUpdate::default()
        };
        state.merge(&update);
        assert_eq!(state.distance_to_next_maneuver, Some(90));
        assert_eq!(state.current_maneuver_list, Some(Vec::new()));
        assert_eq!(state.destination_name.as_deref(), Some("Home"));
    }

    #[test]
    fn maneuver_bytes() {
        let maneuver = RouteGuidanceManeuverUpdate {
            component_identifiers: Some(vec![3]),
            index: Some(1),
            description: Some("Turn right".into()),
            maneuver_type: Some(ManeuverType::Right),
            after_maneuver_road_name: Some("Main St".into()),
            distance_between_maneuver: Some(350),
            distance_between_maneuver_display: Some("350".into()),
            distance_between_maneuver_units: Some(DistanceUnits::Meters),
            driving_side: Some(DrivingSide::RightHand),
            junction_type: Some(JunctionType::Intersection),
            junction_element_angles: vec![-90, 0, 90],
            junction_element_exit_angle: Some(90),
            linked_lane_guidance_information: Some(0),
            ..RouteGuidanceManeuverUpdate::default()
        };
        let bytes = maneuver.to_message().unwrap().encode().unwrap();
        assert_eq!(
            bytes.as_ref(),
            hex::decode(concat!(
                "4040006f5202",
                "000600000003",                   // 0 component 3
                "000600010001",                   // 1 index 1
                "000f00025475726e20726967687400", // 2 "Turn right"
                "0005000302",                     // 3 right
                "000c00044d61696e20537400",       // 4 "Main St"
                "000800050000015e",               // 5 350 m
                "0008000633353000",               // 6 "350"
                "0005000702",                     // 7 m
                "0005000800",                     // 8 right-hand traffic
                "0005000900",                     // 9 intersection
                "0006000affa6",                   // 10 -90
                "0006000a0000",                   // 10 0
                "0006000a005a",                   // 10 90
                "0006000b005a",                   // 11 exit 90
                "0006000c0000",                   // 12 lane guidance 0
            ))
            .unwrap()
        );
        assert_eq!(
            RouteGuidanceManeuverUpdate::from_message(&Message::decode(&bytes).unwrap()),
            Ok(maneuver)
        );
    }

    #[test]
    fn roundabout_exits_outside_1_to_19_do_not_encode() {
        let maneuver = |exit| RouteGuidanceManeuverUpdate {
            maneuver_type: Some(ManeuverType::RoundaboutExit(exit)),
            ..RouteGuidanceManeuverUpdate::default()
        };
        for (exit, bytes) in [
            (1, "4040000b5202000500031c"),  // 3 type 28
            (19, "4040000b5202000500032e"), // 3 type 46
        ] {
            let bytes = hex::decode(bytes).unwrap();
            assert_eq!(
                maneuver(exit).to_message().unwrap().encode().unwrap(),
                bytes
            );
            assert_eq!(
                RouteGuidanceManeuverUpdate::from_message(&Message::decode(&bytes).unwrap()),
                Ok(maneuver(exit))
            );
        }
        // 0 would be 27, 20 would be 47 (sharp left), and 229 and up overflowed.
        for exit in [0, 20, 228, 229, u8::MAX] {
            assert_eq!(
                maneuver(exit).to_message(),
                Err(MessageError::BadParam {
                    id: rgm::MANEUVER_TYPE,
                    reason: "roundabout exit outside 1-19",
                }),
                "exit {exit}"
            );
        }
    }

    #[test]
    fn junction_angles_replace_ones_kept_raw_and_the_reverse() {
        let raw_angle = hex::decode(concat!(
            "404000135202",   // header, length 19
            "000600010001",   // 1 index 1
            "0007000a010203", // 10 angle of 3 bytes: kept raw
        ))
        .unwrap();
        let angles = hex::decode(concat!(
            "404000185202", // header, length 24
            "000600010001", // 1 index 1
            "0006000affa6", // 10 -90
            "0006000a005a", // 10 90
        ))
        .unwrap();
        let decode = |bytes: &[u8]| {
            RouteGuidanceManeuverUpdate::from_message(&Message::decode(bytes).unwrap()).unwrap()
        };
        let mut state = decode(&raw_angle);
        assert_eq!(state.junction_element_angles, []);
        state.merge(&decode(&angles));
        assert_eq!(state, decode(&angles), "the raw angle is gone");
        assert_eq!(state.to_message().unwrap().encode().unwrap(), angles);
        state.merge(&decode(&raw_angle));
        assert_eq!(state, decode(&raw_angle), "-90 and 90 are gone");
        assert_eq!(state.to_message().unwrap().encode().unwrap(), raw_angle);
    }

    #[test]
    fn lanes_with_one_that_does_not_parse_replace_the_lanes_and_the_reverse() {
        let two_lanes = hex::decode(concat!(
            "4040002a5204", // header, length 42
            "000600010000", // 1 index 0
            "000f0002",     // 2 lane
            "000600000000", //   0 position 0
            "0005000100",   //   1 status 0
            "000f0002",     // 2 lane
            "000600000001", //   0 position 1
            "0005000102",   //   1 status 2
        ))
        .unwrap();
        let one_broken = hex::decode(concat!(
            "404000225204",   // header, length 34
            "000600010000",   // 1 index 0
            "000f0002",       // 2 lane
            "000600000001",   //   0 position 1
            "0005000102",     //   1 status 2
            "00070002000900", // 2 a lane that is not a group: kept raw
        ))
        .unwrap();
        let decode = |bytes: &[u8]| {
            LaneGuidanceInformation::from_message(&Message::decode(bytes).unwrap()).unwrap()
        };
        let mut state = decode(&two_lanes);
        state.merge(&decode(&one_broken));
        assert_eq!(state, decode(&one_broken), "lane 0 is gone");
        assert_eq!(state.lanes.len(), 1);
        assert_eq!(state.to_message().unwrap().encode().unwrap(), one_broken);
        state.merge(&decode(&two_lanes));
        assert_eq!(state, decode(&two_lanes), "the raw lane is gone");
        assert_eq!(state.to_message().unwrap().encode().unwrap(), two_lanes);
    }

    #[test]
    fn parses_captured_lane_guidance() {
        // A real iPhone's 0x5204 (Apple Maps, three lanes, the third recommended), with the
        // 6-byte header added.
        let bytes = hex::decode(
            concat!(
                "404000575204",
                "00060000002a",                                // 0 component 42
                "000600010000",                                // 1 index 0
                "001500020006000000000005000100000600 02ffa6", // lane 0: -90
                "001500020006000000010005000100000600020000",  // lane 1: 0
                "001b0002000600000002000500010200060002000000060003005a", // lane 2
            )
            .replace(' ', ""),
        )
        .unwrap();
        let lanes =
            LaneGuidanceInformation::from_message(&Message::decode(&bytes).unwrap()).unwrap();
        assert_eq!(lanes.component_identifiers, Some(vec![42]));
        assert_eq!(lanes.index, Some(0));
        assert_eq!(lanes.description, None);
        assert_eq!(lanes.other, []);
        let lane = |position, status, directions: &[i16], highlight| LaneInformation {
            position: Some(position),
            status: Some(status),
            directions: directions.to_vec(),
            highlight_direction: highlight,
            other: Vec::new(),
        };
        assert_eq!(
            lanes.lanes,
            [
                lane(0, 0, &[-90], None),
                lane(1, 0, &[0], None),
                lane(2, 2, &[0], Some(90)),
            ]
        );
        assert_eq!(lanes.to_message().unwrap().encode().unwrap(), bytes);
    }

    #[test]
    fn maneuver_types_round_trip() {
        for value in 0..=u8::MAX {
            assert_eq!(ManeuverType::from_byte(value).to_byte(), Some(value));
        }
        // Exits 1-19 are 28-46 both ways; no other exit number has a wire value.
        for exit in 0..=u8::MAX {
            let maneuver = ManeuverType::RoundaboutExit(exit);
            let value = (1..=19).contains(&exit).then(|| exit + 27);
            assert_eq!(maneuver.to_byte(), value, "exit {exit}");
            assert_eq!(value.map(ManeuverType::from_byte), value.map(|_| maneuver));
        }
        assert_eq!(ManeuverType::from_byte(28), ManeuverType::RoundaboutExit(1));
        assert_eq!(
            ManeuverType::from_byte(46),
            ManeuverType::RoundaboutExit(19)
        );
        assert_eq!(ManeuverType::from_byte(5), ManeuverType::Other(5));
        assert_eq!(
            RouteGuidanceState::from_byte(5),
            RouteGuidanceState::Rerouting
        );
        assert_eq!(
            RouteGuidanceState::from_byte(3),
            RouteGuidanceState::Other(3)
        );
    }
}
