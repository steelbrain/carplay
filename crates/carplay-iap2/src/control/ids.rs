//! Control-session message and parameter identifiers.
//!
//! [`msg`] holds message identifiers; the other modules hold the parameter identifiers of
//! one message or group parameter each. "A" marks messages the
//! accessory sends, "D" those the device sends.

/// Message identifiers.
pub mod msg {
    /// D: asks for the accessory certificate. No parameters.
    pub const REQUEST_AUTHENTICATION_CERTIFICATE: u16 = 0xAA00;
    /// A: the accessory certificate (PKCS#7 blob, verbatim from the coprocessor).
    pub const AUTHENTICATION_CERTIFICATE: u16 = 0xAA01;
    /// D: the challenge to sign.
    pub const REQUEST_AUTHENTICATION_CHALLENGE_RESPONSE: u16 = 0xAA02;
    /// A: the coprocessor's signature over the challenge.
    pub const AUTHENTICATION_RESPONSE: u16 = 0xAA03;
    /// D: authentication failed. No parameters.
    pub const AUTHENTICATION_FAILED: u16 = 0xAA04;
    /// D: authentication succeeded. No parameters.
    pub const AUTHENTICATION_SUCCEEDED: u16 = 0xAA05;
    /// A: the accessory certificate's serial number.
    pub const ACCESSORY_AUTHENTICATION_SERIAL_NUMBER: u16 = 0xAA06;

    /// D: starts identification. No parameters.
    pub const START_IDENTIFICATION: u16 = 0x1D00;
    /// A: the accessory's identification information.
    pub const IDENTIFICATION_INFORMATION: u16 = 0x1D01;
    /// D: identification accepted. No parameters.
    pub const IDENTIFICATION_ACCEPTED: u16 = 0x1D02;
    /// D: identification rejected; the parameters name the rejected 0x1D01 parameters.
    pub const IDENTIFICATION_REJECTED: u16 = 0x1D03;
    /// A: cancels identification.
    pub const CANCEL_IDENTIFICATION: u16 = 0x1D05;
    /// A: updates identification information.
    pub const IDENTIFICATION_INFORMATION_UPDATE: u16 = 0x1D06;

    /// A: asks for the device's Wi-Fi network. No parameters. Not part of the CarPlay
    /// bootstrap; the shared-network mode uses it, and iOS asks the user first.
    pub const REQUEST_WIFI_INFORMATION: u16 = 0x5700;
    /// D: the device's Wi-Fi network (status, then SSID and passphrase).
    pub const WIFI_INFORMATION: u16 = 0x5701;
    /// D: asks for the accessory's Wi-Fi network. No parameters.
    pub const REQUEST_ACCESSORY_WIFI_CONFIGURATION_INFORMATION: u16 = 0x5702;
    /// A: the accessory's Wi-Fi network (SSID, passphrase, security, channel).
    pub const ACCESSORY_WIFI_CONFIGURATION_INFORMATION: u16 = 0x5703;

    /// A: Bluetooth component information (layout not established).
    pub const BLUETOOTH_COMPONENT_INFORMATION: u16 = 0x4E01;
    /// D: the device's name.
    pub const DEVICE_INFORMATION_UPDATE: u16 = 0x4E09;
    /// D: the device's language.
    pub const DEVICE_LANGUAGE_UPDATE: u16 = 0x4E0A;
    /// D: the device's time and time zone.
    pub const DEVICE_TIME_UPDATE: u16 = 0x4E0B;
    /// D: the device's UUID.
    pub const DEVICE_UUID_UPDATE: u16 = 0x4E0C;
    /// D: whether wireless CarPlay is available on the device.
    pub const WIRELESS_CARPLAY_UPDATE: u16 = 0x4E0D;
    /// D: the device's Bluetooth and USB transport identifiers.
    pub const DEVICE_TRANSPORT_IDENTIFIER_NOTIFICATION: u16 = 0x4E0E;

    /// D: CarPlay availability per transport (simplified connection flow, iOS 14+).
    pub const CARPLAY_AVAILABILITY: u16 = 0x4300;
    /// A: where and how to start the CarPlay session (simplified connection flow).
    pub const CARPLAY_START_SESSION: u16 = 0x4301;

    /// A: subscribes to call state updates; one empty parameter per wanted attribute.
    pub const START_CALL_STATE_UPDATES: u16 = 0x4154;
    /// D: one call's changed attributes.
    pub const CALL_STATE_UPDATE: u16 = 0x4155;
    /// A: ends the call state subscription. No parameters.
    pub const STOP_CALL_STATE_UPDATES: u16 = 0x4156;
    /// A: subscribes to communications updates; one empty parameter per wanted attribute.
    pub const START_COMMUNICATIONS_UPDATES: u16 = 0x4157;
    /// D: changed cellular and call-capability attributes.
    pub const COMMUNICATIONS_UPDATE: u16 = 0x4158;
    /// A: ends the communications subscription. No parameters.
    pub const STOP_COMMUNICATIONS_UPDATES: u16 = 0x4159;

    /// A: subscribes to Now Playing; groups of empty parameters name the attributes.
    pub const START_NOW_PLAYING_UPDATES: u16 = 0x5000;
    /// D: changed media item and playback attributes.
    pub const NOW_PLAYING_UPDATE: u16 = 0x5001;
    /// A: ends the Now Playing subscription. No parameters.
    pub const STOP_NOW_PLAYING_UPDATES: u16 = 0x5002;
    /// A: seeks or jumps in the queue on a direct user action (not sent by this crate).
    pub const SET_NOW_PLAYING_INFORMATION: u16 = 0x5003;

    /// A: subscribes to route guidance for the named display components.
    pub const START_ROUTE_GUIDANCE_UPDATES: u16 = 0x5200;
    /// D: changed route attributes.
    pub const ROUTE_GUIDANCE_UPDATE: u16 = 0x5201;
    /// D: one maneuver's attributes.
    pub const ROUTE_GUIDANCE_MANEUVER_UPDATE: u16 = 0x5202;
    /// A: ends the route guidance subscription.
    pub const STOP_ROUTE_GUIDANCE_UPDATES: u16 = 0x5203;
    /// D: lane guidance for one junction.
    pub const LANE_GUIDANCE_INFORMATION: u16 = 0x5204;

    /// A: subscribes to power updates; one empty parameter per wanted attribute.
    pub const START_POWER_UPDATES: u16 = 0xAE00;
    /// D: changed power and battery attributes.
    pub const POWER_UPDATE: u16 = 0xAE01;
    /// A: ends the power subscription. No parameters.
    pub const STOP_POWER_UPDATES: u16 = 0xAE02;
}

/// Parameter of the authentication messages 0xAA01, 0xAA02 and 0xAA03.
pub mod authentication {
    /// The certificate, challenge or response (blob).
    pub const DATA: u16 = 0;
}

/// Parameters of IdentificationInformation (0x1D01).
pub mod identification {
    /// utf8.
    pub const NAME: u16 = 0;
    /// utf8.
    pub const MODEL_IDENTIFIER: u16 = 1;
    /// utf8.
    pub const MANUFACTURER: u16 = 2;
    /// utf8.
    pub const SERIAL_NUMBER: u16 = 3;
    /// utf8.
    pub const FIRMWARE_VERSION: u16 = 4;
    /// utf8.
    pub const HARDWARE_VERSION: u16 = 5;
    /// uint16 array of message identifiers.
    pub const MESSAGES_SENT_BY_ACCESSORY: u16 = 6;
    /// uint16 array of message identifiers.
    pub const MESSAGES_RECEIVED_FROM_DEVICE: u16 = 7;
    /// enum: 0 none, 1 reserved, 2 advanced.
    pub const POWER_PROVIDING_CAPABILITY: u16 = 8;
    /// uint16, milliamperes.
    pub const MAXIMUM_CURRENT_DRAWN_FROM_DEVICE: u16 = 9;
    /// group, repeatable.
    pub const SUPPORTED_EXTERNAL_ACCESSORY_PROTOCOL: u16 = 10;
    /// utf8.
    pub const APP_MATCH_TEAM_ID: u16 = 11;
    /// utf8, e.g. "en".
    pub const CURRENT_LANGUAGE: u16 = 12;
    /// utf8, repeated once per language.
    pub const SUPPORTED_LANGUAGE: u16 = 13;
    /// group.
    pub const SERIAL_TRANSPORT_COMPONENT: u16 = 14;
    /// group.
    pub const USB_DEVICE_TRANSPORT_COMPONENT: u16 = 15;
    /// group.
    pub const USB_HOST_TRANSPORT_COMPONENT: u16 = 16;
    /// group, see [`super::bluetooth_transport`].
    pub const BLUETOOTH_TRANSPORT_COMPONENT: u16 = 17;
    /// group, repeatable.
    pub const IAP2_HID_COMPONENT: u16 = 18;
    /// group, see [`super::vehicle_information`].
    pub const VEHICLE_INFORMATION_COMPONENT: u16 = 20;
    /// group.
    pub const VEHICLE_STATUS_COMPONENT: u16 = 21;
    /// group.
    pub const LOCATION_INFORMATION_COMPONENT: u16 = 22;
    /// group, see [`super::wireless_carplay_transport`].
    pub const WIRELESS_CARPLAY_TRANSPORT_COMPONENT: u16 = 24;
    /// group, repeatable, see [`super::route_guidance_display`].
    pub const ROUTE_GUIDANCE_DISPLAY_COMPONENT: u16 = 30;
    /// utf8.
    pub const PRODUCT_PLAN_UID: u16 = 34;
}

/// Sub-parameters of the route guidance display component (0x1D01 ID 30).
pub mod route_guidance_display {
    /// uint16, unique per component.
    pub const IDENTIFIER: u16 = 0;
    /// utf8.
    pub const NAME: u16 = 1;
    /// uint16.
    pub const MAX_CURRENT_ROAD_NAME_LENGTH: u16 = 2;
    /// uint16.
    pub const MAX_DESTINATION_NAME_LENGTH: u16 = 3;
    /// uint16.
    pub const MAX_AFTER_MANEUVER_ROAD_NAME_LENGTH: u16 = 4;
    /// uint16.
    pub const MAX_MANEUVER_DESCRIPTION_LENGTH: u16 = 5;
    /// uint16: maneuvers the accessory keeps.
    pub const MAX_GUIDANCE_MANEUVER_STORAGE_CAPACITY: u16 = 6;
    /// uint16.
    pub const MAX_LANE_GUIDANCE_DESCRIPTION_LENGTH: u16 = 7;
    /// uint16: lane guidance entries the accessory keeps.
    pub const MAX_LANE_GUIDANCE_STORAGE_CAPACITY: u16 = 8;
}

/// Sub-parameters common to every transport component group (0x1D01 IDs 14-17 and 24).
pub mod transport_component {
    /// uint16, unique per component.
    pub const IDENTIFIER: u16 = 0;
    /// utf8.
    pub const NAME: u16 = 1;
    /// none: the transport carries iAP2.
    pub const SUPPORTS_IAP2_CONNECTION: u16 = 2;
}

/// Sub-parameters specific to the Bluetooth transport component (0x1D01 ID 17).
pub mod bluetooth_transport {
    /// blob\[6\]: the accessory's Bluetooth MAC address in display order.
    pub const MEDIA_ACCESS_CONTROL_ADDRESS: u16 = 3;
}

/// Sub-parameters specific to the wireless CarPlay transport component (0x1D01 ID 24).
pub mod wireless_carplay_transport {
    /// none: the transport supports CarPlay.
    pub const SUPPORTS_CARPLAY: u16 = 4;
}

/// Sub-parameters of the vehicle information component (0x1D01 ID 20).
pub mod vehicle_information {
    /// uint16, unique per component.
    pub const IDENTIFIER: u16 = 0;
    /// utf8.
    pub const NAME: u16 = 1;
    /// enum, repeatable: 0 gasoline, 1 diesel, 2 electric, 3 CNG.
    pub const ENGINE_TYPE: u16 = 2;
    /// utf8.
    pub const DISPLAY_NAME: u16 = 6;
}

/// Parameters of WiFiInformation (0x5701). Only the status has one identifier; the rest
/// is numbered two ways ([`ssid_first`](self::wifi_information::ssid_first),
/// [`security_first`](self::wifi_information::security_first)), so parsers decide by
/// type and content where the identifiers clash.
pub mod wifi_information {
    /// enum: 0 success, 1 the user declined, 2 no information available.
    pub const STATUS: u16 = 0;

    /// SSID first.
    pub mod ssid_first {
        /// utf8.
        pub const SSID: u16 = 1;
        /// utf8.
        pub const PASSPHRASE: u16 = 2;
    }

    /// Security type first.
    pub mod security_first {
        /// enum, as in 0x5703: 0 none, 1 WEP, 2 WPA/WPA2 Personal.
        pub const SECURITY_TYPE: u16 = 1;
        /// utf8.
        pub const SSID: u16 = 2;
        /// utf8.
        pub const PASSPHRASE: u16 = 3;
    }
}

/// Parameters of AccessoryWiFiConfigurationInformation (0x5703).
pub mod wifi_configuration {
    /// utf8.
    pub const SSID: u16 = 1;
    /// utf8.
    pub const PASSPHRASE: u16 = 2;
    /// enum: 0 none, 1 WEP, 2 WPA/WPA2 Personal.
    pub const SECURITY_TYPE: u16 = 3;
    /// uint8.
    pub const CHANNEL: u16 = 4;
}

/// Parameter of the single-value device notifications 0x4E09, 0x4E0A and 0x4E0C.
pub mod device_update {
    /// utf8: the device name (0x4E09), language (0x4E0A) or UUID (0x4E0C).
    pub const VALUE: u16 = 0;
}

/// Parameters of DeviceTimeUpdate (0x4E0B).
pub mod device_time {
    /// uint64: seconds.
    pub const SECONDS: u16 = 0;
    /// int16: time-zone offset in minutes.
    pub const TIME_ZONE_OFFSET_MINUTES: u16 = 1;
    /// int8: daylight-saving offset in minutes.
    pub const DAYLIGHT_SAVING_OFFSET_MINUTES: u16 = 2;
}

/// Parameters of WirelessCarPlayUpdate (0x4E0D).
pub mod wireless_carplay_update {
    /// enum: 0 unavailable, 1 available.
    pub const STATUS: u16 = 0;
}

/// Parameters of DeviceTransportIdentifierNotification (0x4E0E).
pub mod device_transport_identifiers {
    /// utf8: the device's Bluetooth transport identifier (its MAC as text).
    pub const BLUETOOTH: u16 = 0;
    /// utf8: the device's USB transport identifier.
    pub const USB: u16 = 1;
}

/// Parameters of CarPlayAvailability (0x4300).
pub mod carplay_availability {
    /// group, see [`availability`].
    pub const WIRED: u16 = 0;
    /// group, see [`availability`].
    pub const WIRELESS: u16 = 1;
    /// group: 0 available (uint8).
    pub const THEME_ASSETS: u16 = 2;

    /// Sub-parameters of the wired and wireless groups.
    pub mod availability {
        /// uint8/bool.
        pub const AVAILABLE: u16 = 0;
        /// utf8: the USB (wired) or Bluetooth (wireless) transport identifier.
        pub const TRANSPORT_IDENTIFIER: u16 = 1;
    }
}

/// Parameters of CarPlayStartSession (0x4301).
pub mod carplay_start_session {
    /// group: 0 IP address (utf8, repeatable), 1 reserved (uint32).
    pub const WIRED: u16 = 0;
    /// group, see [`wireless`].
    pub const WIRELESS: u16 = 1;
    /// uint32: the AirPlay port.
    pub const PORT: u16 = 2;
    /// utf8: the AirPlay device identifier (MAC-format string).
    pub const DEVICE_IDENTIFIER: u16 = 3;
    /// utf8: the AirPlay pairing public key, hex.
    pub const PUBLIC_KEY: u16 = 4;
    /// utf8: the AirPlay source version.
    pub const SOURCE_VERSION: u16 = 5;
    /// utf8: the SDK version.
    pub const SDK_VERSION: u16 = 6;
    /// uint8/bool: supports mutual authentication.
    pub const SUPPORTS_MUTUAL_AUTHENTICATION: u16 = 8;

    /// Sub-parameters of the wireless group.
    pub mod wireless {
        /// utf8.
        pub const SSID: u16 = 0;
        /// utf8.
        pub const PASSPHRASE: u16 = 1;
        /// uint8.
        pub const CHANNEL: u16 = 2;
        /// utf8, repeatable.
        pub const IP_ADDRESS: u16 = 3;
        /// uint8: 3 WPA3 transition, 4 WPA3 only; omitted for WPA2.
        pub const SECURITY_TYPE: u16 = 4;
    }
}

/// Parameters of StartNowPlayingUpdates (0x5000) and NowPlayingUpdate (0x5001).
pub mod now_playing {
    /// group: media item attributes ([`super::media_item`]); in 0x5000 one empty
    /// parameter per wanted attribute.
    pub const MEDIA_ITEM_ATTRIBUTES: u16 = 0;
    /// group: playback attributes ([`super::playback`]); in 0x5000 one empty parameter per
    /// wanted attribute.
    pub const PLAYBACK_ATTRIBUTES: u16 = 1;
}

/// Media item attributes (0x5000/0x5001 group 0).
pub mod media_item {
    /// uint64.
    pub const PERSISTENT_IDENTIFIER: u16 = 0;
    /// utf8.
    pub const TITLE: u16 = 1;
    /// uint32 bitmask: bit 0 music, 1 podcast, 2 audiobook.
    pub const MEDIA_TYPE: u16 = 2;
    /// uint8.
    pub const RATING: u16 = 3;
    /// uint32, milliseconds.
    pub const PLAYBACK_DURATION_MS: u16 = 4;
    /// uint64.
    pub const ALBUM_PERSISTENT_IDENTIFIER: u16 = 5;
    /// utf8.
    pub const ALBUM_TITLE: u16 = 6;
    /// uint16.
    pub const ALBUM_TRACK_NUMBER: u16 = 7;
    /// uint16.
    pub const ALBUM_TRACK_COUNT: u16 = 8;
    /// uint16.
    pub const ALBUM_DISC_NUMBER: u16 = 9;
    /// uint16.
    pub const ALBUM_DISC_COUNT: u16 = 10;
    /// uint64.
    pub const ARTIST_PERSISTENT_IDENTIFIER: u16 = 11;
    /// utf8.
    pub const ARTIST: u16 = 12;
    /// uint64.
    pub const ALBUM_ARTIST_PERSISTENT_IDENTIFIER: u16 = 13;
    /// utf8.
    pub const ALBUM_ARTIST: u16 = 14;
    /// uint64.
    pub const GENRE_PERSISTENT_IDENTIFIER: u16 = 15;
    /// utf8.
    pub const GENRE: u16 = 16;
    /// uint64.
    pub const COMPOSER_PERSISTENT_IDENTIFIER: u16 = 17;
    /// utf8.
    pub const COMPOSER: u16 = 18;
    /// bool.
    pub const IS_PART_OF_COMPILATION: u16 = 19;
    /// bool (or empty flag).
    pub const IS_LIKE_SUPPORTED: u16 = 21;
    /// bool (or empty flag).
    pub const IS_BAN_SUPPORTED: u16 = 22;
    /// bool (or empty flag).
    pub const IS_LIKED: u16 = 23;
    /// bool (or empty flag).
    pub const IS_BANNED: u16 = 24;
    /// bool (or empty flag).
    pub const IS_RESIDENT_ON_DEVICE: u16 = 25;
    /// uint8: the file transfer that carries the artwork.
    pub const ARTWORK_FILE_TRANSFER_IDENTIFIER: u16 = 26;
    /// uint16.
    pub const CHAPTER_COUNT: u16 = 27;
}

/// Playback attributes (0x5000/0x5001 group 1).
pub mod playback {
    /// enum uint8: 0 stopped, 1 playing, 2 paused, 3 seek forward, 4 seek backward.
    pub const STATUS: u16 = 0;
    /// uint32, milliseconds.
    pub const ELAPSED_TIME_MS: u16 = 1;
    /// uint32.
    pub const QUEUE_INDEX: u16 = 2;
    /// uint32.
    pub const QUEUE_COUNT: u16 = 3;
    /// uint32.
    pub const QUEUE_CHAPTER_INDEX: u16 = 4;
    /// enum uint8: 0 off, 1 songs, 2 albums.
    pub const SHUFFLE_MODE: u16 = 5;
    /// enum uint8: 0 off, 1 one, 2 all.
    pub const REPEAT_MODE: u16 = 6;
    /// utf8.
    pub const APP_NAME: u16 = 7;
    /// utf8.
    pub const MEDIA_LIBRARY_UNIQUE_IDENTIFIER: u16 = 8;
    /// bool (or empty flag).
    pub const APPLE_MUSIC_RADIO_AD: u16 = 9;
    /// utf8.
    pub const APPLE_MUSIC_RADIO_STATION_NAME: u16 = 10;
    /// uint16, hundredths of normal speed.
    pub const PLAYBACK_SPEED: u16 = 12;
    /// bool (or empty flag): 0x5003 elapsed-time seeks are accepted.
    pub const SET_ELAPSED_TIME_AVAILABLE: u16 = 13;
    /// bool (or empty flag).
    pub const QUEUE_LIST_AVAILABLE: u16 = 14;
    /// uint8.
    pub const QUEUE_LIST_TRANSFER_IDENTIFIER: u16 = 15;
    /// utf8.
    pub const APP_BUNDLE_IDENTIFIER: u16 = 16;
    /// empty flag (in 0x5000 a uint32 transfer size).
    pub const QUEUE_LIST_CONTENT_TRANSFER: u16 = 17;
}

/// Parameters of SetNowPlayingInformation (0x5003).
pub mod set_now_playing {
    /// uint32, milliseconds.
    pub const ELAPSED_TIME_MS: u16 = 0;
    /// uint32.
    pub const PLAYBACK_QUEUE_INDEX: u16 = 1;
}

/// Parameters of StartRouteGuidanceUpdates (0x5200) and StopRouteGuidanceUpdates (0x5203).
pub mod start_route_guidance {
    /// uint16, repeatable: route guidance display component identifiers.
    pub const COMPONENT_IDENTIFIER: u16 = 0;
    /// none: send the source (app) name.
    pub const SOURCE_NAME: u16 = 1;
    /// none: send whether the source supports route guidance.
    pub const SOURCE_SUPPORTS_ROUTE_GUIDANCE: u16 = 2;
    /// none: the accessory shows exit information.
    pub const SUPPORTS_EXIT_INFO: u16 = 3;
    /// none: send the destination time-zone offset.
    pub const DESTINATION_TIME_ZONE_OFFSET: u16 = 4;
}

/// Parameters of RouteGuidanceUpdate (0x5201).
pub mod route_guidance {
    /// uint16 list: component identifiers.
    pub const COMPONENT_IDENTIFIERS: u16 = 0;
    /// enum uint8: 0 no route, 1 active, 2 arrived, 5 rerouting.
    pub const STATE: u16 = 1;
    /// enum uint8: 0 continue, 2 prepare, 3 execute.
    pub const MANEUVER_STATE: u16 = 2;
    /// utf8.
    pub const CURRENT_ROAD_NAME: u16 = 3;
    /// utf8.
    pub const DESTINATION_NAME: u16 = 4;
    /// uint64: estimated time of arrival, seconds since 1970.
    pub const ESTIMATED_TIME_OF_ARRIVAL: u16 = 5;
    /// uint64, seconds.
    pub const TIME_REMAINING_TO_DESTINATION: u16 = 6;
    /// uint32, metres.
    pub const DISTANCE_REMAINING: u16 = 7;
    /// utf8.
    pub const DISTANCE_REMAINING_DISPLAY: u16 = 8;
    /// enum uint8, see [`DistanceUnits`](crate::control::route_guidance::DistanceUnits).
    pub const DISTANCE_REMAINING_UNITS: u16 = 9;
    /// uint32, metres.
    pub const DISTANCE_TO_NEXT_MANEUVER: u16 = 10;
    /// utf8.
    pub const DISTANCE_TO_NEXT_MANEUVER_DISPLAY: u16 = 11;
    /// enum uint8, see [`DistanceUnits`](crate::control::route_guidance::DistanceUnits).
    pub const DISTANCE_TO_NEXT_MANEUVER_UNITS: u16 = 12;
    /// uint16 list: indexes of the current maneuvers.
    pub const CURRENT_MANEUVER_LIST: u16 = 13;
    /// uint16.
    pub const MANEUVER_COUNT: u16 = 14;
    /// bool.
    pub const VISIBLE_IN_APP: u16 = 15;
    /// uint16.
    pub const LANE_GUIDANCE_INDEX: u16 = 16;
    /// uint16.
    pub const LANE_GUIDANCE_TOTAL_COUNT: u16 = 17;
    /// bool.
    pub const LANE_GUIDANCE_SHOWING: u16 = 18;
    /// utf8.
    pub const SOURCE_NAME: u16 = 19;
    /// bool.
    pub const SOURCE_SUPPORTS_ROUTE_GUIDANCE: u16 = 20;
    /// int16, minutes.
    pub const DESTINATION_TIME_ZONE_OFFSET_MINUTES: u16 = 21;
}

/// Parameters of RouteGuidanceManeuverUpdate (0x5202).
pub mod route_guidance_maneuver {
    /// uint16 list: component identifiers.
    pub const COMPONENT_IDENTIFIERS: u16 = 0;
    /// uint16.
    pub const INDEX: u16 = 1;
    /// utf8.
    pub const DESCRIPTION: u16 = 2;
    /// enum uint8.
    pub const MANEUVER_TYPE: u16 = 3;
    /// utf8.
    pub const AFTER_MANEUVER_ROAD_NAME: u16 = 4;
    /// uint32, metres.
    pub const DISTANCE_BETWEEN_MANEUVER: u16 = 5;
    /// utf8.
    pub const DISTANCE_BETWEEN_MANEUVER_DISPLAY: u16 = 6;
    /// enum uint8, see [`DistanceUnits`](crate::control::route_guidance::DistanceUnits).
    pub const DISTANCE_BETWEEN_MANEUVER_UNITS: u16 = 7;
    /// enum uint8: 0 right-hand traffic, 1 left-hand traffic.
    pub const DRIVING_SIDE: u16 = 8;
    /// enum uint8: 0 intersection, 1 roundabout.
    pub const JUNCTION_TYPE: u16 = 9;
    /// int16, repeatable: angles of the junction's roads, degrees.
    pub const JUNCTION_ELEMENT_ANGLE: u16 = 10;
    /// int16, degrees.
    pub const JUNCTION_ELEMENT_EXIT_ANGLE: u16 = 11;
    /// uint16: the lane guidance index that belongs to this maneuver.
    pub const LINKED_LANE_GUIDANCE_INFORMATION: u16 = 12;
    /// utf8.
    pub const EXIT_INFO: u16 = 13;
}

/// Parameters of LaneGuidanceInformation (0x5204).
pub mod lane_guidance {
    /// uint16 list: component identifiers.
    pub const COMPONENT_IDENTIFIERS: u16 = 0;
    /// uint16.
    pub const INDEX: u16 = 1;
    /// group, repeatable, see [`lane`].
    pub const LANE_INFORMATION: u16 = 2;
    /// utf8.
    pub const DESCRIPTION: u16 = 3;

    /// Sub-parameters of one lane.
    pub mod lane {
        /// uint16: position, left to right.
        pub const POSITION: u16 = 0;
        /// enum uint8: 2 marks the recommended lane.
        pub const STATUS: u16 = 1;
        /// int16, repeatable: directions the lane allows, degrees.
        pub const DIRECTION: u16 = 2;
        /// int16: the highlighted direction, degrees.
        pub const HIGHLIGHT_DIRECTION: u16 = 3;
    }
}

/// Parameters of CallStateUpdate (0x4155); StartCallStateUpdates (0x4154) carries one empty
/// parameter per wanted ID.
pub mod call_state {
    /// utf8: the remote party's number or address.
    pub const REMOTE_ID: u16 = 0;
    /// utf8.
    pub const DISPLAY_NAME: u16 = 1;
    /// enum uint8: 0 disconnected, 1 sending, 2 ringing, 3 connecting, 4 active, 5 held,
    /// 6 disconnecting.
    pub const STATUS: u16 = 2;
    /// enum uint8: 1 incoming, 2 outgoing.
    pub const DIRECTION: u16 = 3;
    /// utf8.
    pub const CALL_UUID: u16 = 4;
    /// utf8.
    pub const ADDRESS_BOOK_ID: u16 = 6;
    /// utf8.
    pub const LABEL: u16 = 7;
    /// enum uint8: 1 telephony, 2 FaceTime audio, 3 FaceTime video.
    pub const SERVICE: u16 = 8;
    /// bool.
    pub const IS_CONFERENCED: u16 = 9;
    /// uint8.
    pub const CONFERENCE_GROUP: u16 = 10;
    /// enum uint8: 0 ended, 1 declined, 2 failed.
    pub const DISCONNECT_REASON: u16 = 11;
    /// uint64: seconds since 1970.
    pub const START_TIMESTAMP: u16 = 12;
}

/// Parameters of CommunicationsUpdate (0x4158); StartCommunicationsUpdates (0x4157)
/// carries one empty parameter per wanted ID.
pub mod communications {
    /// uint8: signal bars.
    pub const SIGNAL_STRENGTH: u16 = 0;
    /// enum uint8.
    pub const REGISTRATION_STATUS: u16 = 1;
    /// bool.
    pub const AIRPLANE_MODE_STATUS: u16 = 2;
    /// utf8.
    pub const CARRIER_NAME: u16 = 4;
    /// bool.
    pub const CELLULAR_SUPPORTED: u16 = 5;
    /// bool.
    pub const TELEPHONY_ENABLED: u16 = 6;
    /// bool.
    pub const FACETIME_AUDIO_ENABLED: u16 = 7;
    /// bool.
    pub const FACETIME_VIDEO_ENABLED: u16 = 8;
    /// bool.
    pub const MUTE_STATUS: u16 = 9;
    /// uint8.
    pub const CURRENT_CALL_COUNT: u16 = 10;
    /// uint8.
    pub const NEW_VOICEMAIL_COUNT: u16 = 11;
    /// bool.
    pub const INITIATE_CALL_AVAILABLE: u16 = 12;
    /// bool.
    pub const END_AND_ACCEPT_AVAILABLE: u16 = 13;
    /// bool.
    pub const HOLD_AND_ACCEPT_AVAILABLE: u16 = 14;
    /// bool.
    pub const SWAP_AVAILABLE: u16 = 15;
    /// bool.
    pub const MERGE_AVAILABLE: u16 = 16;
    /// bool.
    pub const HOLD_AVAILABLE: u16 = 17;
}

/// Parameters of PowerUpdate (0xAE01); StartPowerUpdates (0xAE00) carries one empty
/// parameter per wanted ID.
pub mod power {
    /// uint16, milliamperes.
    pub const MAXIMUM_CURRENT_DRAWN_FROM_ACCESSORY: u16 = 0;
    /// bool.
    pub const DEVICE_BATTERY_WILL_CHARGE_IF_POWER_IS_PRESENT: u16 = 1;
    /// enum uint8.
    pub const ACCESSORY_POWER_MODE: u16 = 2;
    /// bool.
    pub const IS_EXTERNAL_CHARGER_CONNECTED: u16 = 4;
    /// enum uint8.
    pub const BATTERY_CHARGING_STATE: u16 = 5;
    /// uint16.
    pub const BATTERY_CHARGE_LEVEL: u16 = 6;
}
