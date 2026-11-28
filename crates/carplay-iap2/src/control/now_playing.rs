//! Now Playing: StartNowPlayingUpdates (0x5000), NowPlayingUpdate (0x5001),
//! StopNowPlayingUpdates (0x5002) and SetNowPlayingInformation (0x5003).
//!
//! The accessory names the attributes it wants in 0x5000; the device then sends 0x5001
//! whenever one of them changes, carrying **only the changed attributes**. Every field is
//! therefore optional: keep a [`NowPlayingUpdate`] as the current state and
//! [`NowPlayingUpdate::merge`] each update into it. The artwork itself arrives on the file
//! transfer session ([`crate::file_transfer`]); the media item names the transfer in
//! [`MediaItemAttributes::artwork_file_transfer_identifier`].

use super::attributes::{attribute_message, attributes, wire_enum};
use super::ids::{
    media_item as mi, msg, now_playing as np, playback as pb, set_now_playing as snp,
};
use super::{Message, MessageError, Param};

wire_enum! {
    /// PlaybackStatus (playback attribute 0).
    pub enum PlaybackStatus {
        /// 0.
        Stopped = 0,
        /// 1.
        Playing = 1,
        /// 2.
        Paused = 2,
        /// 3.
        SeekForward = 3,
        /// 4.
        SeekBackward = 4,
    }
}

wire_enum! {
    /// PlaybackShuffleMode (playback attribute 5).
    pub enum ShuffleMode {
        /// 0.
        Off = 0,
        /// 1.
        Songs = 1,
        /// 2.
        Albums = 2,
    }
}

wire_enum! {
    /// PlaybackRepeatMode (playback attribute 6).
    pub enum RepeatMode {
        /// 0.
        Off = 0,
        /// 1: repeat the current item.
        One = 1,
        /// 2.
        All = 2,
    }
}

attributes! {
    /// The now-playing media item (0x5001 group 0). Only changed attributes are present in
    /// one update.
    pub struct MediaItemAttributes {
        /// 0: persistent identifier of the item.
        mi::PERSISTENT_IDENTIFIER => persistent_identifier: Option<u64>,
        /// 1.
        mi::TITLE => title: Option<String>,
        /// 2: media type bitmask (bit 0 music, 1 podcast, 2 audiobook).
        mi::MEDIA_TYPE => media_type: Option<u32>,
        /// 3.
        mi::RATING => rating: Option<u8>,
        /// 4: duration in milliseconds.
        mi::PLAYBACK_DURATION_MS => duration_ms: Option<u32>,
        /// 5.
        mi::ALBUM_PERSISTENT_IDENTIFIER => album_persistent_identifier: Option<u64>,
        /// 6.
        mi::ALBUM_TITLE => album_title: Option<String>,
        /// 7.
        mi::ALBUM_TRACK_NUMBER => album_track_number: Option<u16>,
        /// 8.
        mi::ALBUM_TRACK_COUNT => album_track_count: Option<u16>,
        /// 9.
        mi::ALBUM_DISC_NUMBER => album_disc_number: Option<u16>,
        /// 10.
        mi::ALBUM_DISC_COUNT => album_disc_count: Option<u16>,
        /// 11.
        mi::ARTIST_PERSISTENT_IDENTIFIER => artist_persistent_identifier: Option<u64>,
        /// 12.
        mi::ARTIST => artist: Option<String>,
        /// 13.
        mi::ALBUM_ARTIST_PERSISTENT_IDENTIFIER => album_artist_persistent_identifier: Option<u64>,
        /// 14.
        mi::ALBUM_ARTIST => album_artist: Option<String>,
        /// 15.
        mi::GENRE_PERSISTENT_IDENTIFIER => genre_persistent_identifier: Option<u64>,
        /// 16.
        mi::GENRE => genre: Option<String>,
        /// 17.
        mi::COMPOSER_PERSISTENT_IDENTIFIER => composer_persistent_identifier: Option<u64>,
        /// 18.
        mi::COMPOSER => composer: Option<String>,
        /// 19.
        mi::IS_PART_OF_COMPILATION => is_part_of_compilation: Option<bool>,
        /// 21.
        mi::IS_LIKE_SUPPORTED => is_like_supported: Option<bool>,
        /// 22.
        mi::IS_BAN_SUPPORTED => is_ban_supported: Option<bool>,
        /// 23.
        mi::IS_LIKED => is_liked: Option<bool>,
        /// 24.
        mi::IS_BANNED => is_banned: Option<bool>,
        /// 25.
        mi::IS_RESIDENT_ON_DEVICE => is_resident_on_device: Option<bool>,
        /// 26: the file transfer that carries this item's artwork; match it against
        /// [`AccessoryEvent::NowPlayingArtwork`](crate::accessory::AccessoryEvent::NowPlayingArtwork).
        /// An iPhone with nothing playing was seen sending 0x80 with no transfer following.
        mi::ARTWORK_FILE_TRANSFER_IDENTIFIER => artwork_file_transfer_identifier: Option<u8>,
        /// 27.
        mi::CHAPTER_COUNT => chapter_count: Option<u16>,
    }
}

attributes! {
    /// Playback state (0x5001 group 1). Only changed attributes are present in one update.
    pub struct PlaybackAttributes {
        /// 0.
        pb::STATUS => status: Option<PlaybackStatus>,
        /// 1: elapsed time in milliseconds, as of this update.
        pb::ELAPSED_TIME_MS => elapsed_time_ms: Option<u32>,
        /// 2.
        pb::QUEUE_INDEX => queue_index: Option<u32>,
        /// 3.
        pb::QUEUE_COUNT => queue_count: Option<u32>,
        /// 4.
        pb::QUEUE_CHAPTER_INDEX => queue_chapter_index: Option<u32>,
        /// 5.
        pb::SHUFFLE_MODE => shuffle_mode: Option<ShuffleMode>,
        /// 6.
        pb::REPEAT_MODE => repeat_mode: Option<RepeatMode>,
        /// 7: the playing app's display name.
        pb::APP_NAME => app_name: Option<String>,
        /// 8.
        pb::MEDIA_LIBRARY_UNIQUE_IDENTIFIER => media_library_unique_identifier: Option<String>,
        /// 9.
        pb::APPLE_MUSIC_RADIO_AD => apple_music_radio_ad: Option<bool>,
        /// 10.
        pb::APPLE_MUSIC_RADIO_STATION_NAME => apple_music_radio_station_name: Option<String>,
        /// 12: playback speed; two sources read it as hundredths of normal speed.
        pb::PLAYBACK_SPEED => playback_speed: Option<u16>,
        /// 13: the device accepts SetNowPlayingInformation (0x5003) seeks.
        pb::SET_ELAPSED_TIME_AVAILABLE => set_elapsed_time_available: Option<bool>,
        /// 14.
        pb::QUEUE_LIST_AVAILABLE => queue_list_available: Option<bool>,
        /// 15.
        pb::QUEUE_LIST_TRANSFER_IDENTIFIER => queue_list_transfer_identifier: Option<u8>,
        /// 16: the playing app's bundle identifier.
        pb::APP_BUNDLE_IDENTIFIER => app_bundle_identifier: Option<String>,
        /// 17.
        pb::QUEUE_LIST_CONTENT_TRANSFER => queue_list_content_transfer: Option<bool>,
    }
}

attributes! {
    /// NowPlayingUpdate (0x5001): the changed media item and playback attributes.
    ///
    /// iOS sends only what changed, so keep one value as the current state and
    /// [`merge`](NowPlayingUpdate::merge) every update into it. When the item changes
    /// (a new `persistent_identifier` or title), the device sends the new item's
    /// attributes; attributes it no longer has may be absent rather than cleared.
    pub struct NowPlayingUpdate {
        /// Group 0.
        np::MEDIA_ITEM_ATTRIBUTES => media_item: Option<MediaItemAttributes>,
        /// Group 1.
        np::PLAYBACK_ATTRIBUTES => playback: Option<PlaybackAttributes>,
    }
}

attribute_message!(NowPlayingUpdate, msg::NOW_PLAYING_UPDATE, "0x5001");

attributes! {
    /// SetNowPlayingInformation (0x5003): seek or jump in the queue, only on a direct user
    /// action and only while [`PlaybackAttributes::set_elapsed_time_available`] is true.
    /// Not declared or sent by [`crate::accessory::Accessory`].
    pub struct SetNowPlayingInformation {
        /// 0: elapsed time in milliseconds.
        snp::ELAPSED_TIME_MS => elapsed_time_ms: Option<u32>,
        /// 1: queue index.
        snp::PLAYBACK_QUEUE_INDEX => playback_queue_index: Option<u32>,
    }
}

attribute_message!(
    SetNowPlayingInformation,
    msg::SET_NOW_PLAYING_INFORMATION,
    "0x5003"
);

/// Media item attributes [`StartNowPlayingUpdates::standard`] asks for: 0-14, 16, 18, 19,
/// 21-24, 26 (only with artwork) and 27. Real iPhones accepted each of these in a working
/// accessory's request.
pub const STANDARD_MEDIA_ITEM_ATTRIBUTES: [u16; 24] = [
    mi::PERSISTENT_IDENTIFIER,
    mi::TITLE,
    mi::MEDIA_TYPE,
    mi::RATING,
    mi::PLAYBACK_DURATION_MS,
    mi::ALBUM_PERSISTENT_IDENTIFIER,
    mi::ALBUM_TITLE,
    mi::ALBUM_TRACK_NUMBER,
    mi::ALBUM_TRACK_COUNT,
    mi::ALBUM_DISC_NUMBER,
    mi::ALBUM_DISC_COUNT,
    mi::ARTIST_PERSISTENT_IDENTIFIER,
    mi::ARTIST,
    mi::ALBUM_ARTIST_PERSISTENT_IDENTIFIER,
    mi::ALBUM_ARTIST,
    mi::GENRE,
    mi::COMPOSER,
    mi::IS_PART_OF_COMPILATION,
    mi::IS_LIKE_SUPPORTED,
    mi::IS_BAN_SUPPORTED,
    mi::IS_LIKED,
    mi::IS_BANNED,
    mi::ARTWORK_FILE_TRANSFER_IDENTIFIER,
    mi::CHAPTER_COUNT,
];

/// Playback attributes [`StartNowPlayingUpdates::standard`] asks for: 0-10, 12, 13 and 16.
/// The queue-list attributes (14, 15, 17) are left out: one source reports that iOS
/// ignores the whole request when they are listed without their companion request group.
pub const STANDARD_PLAYBACK_ATTRIBUTES: [u16; 14] = [
    pb::STATUS,
    pb::ELAPSED_TIME_MS,
    pb::QUEUE_INDEX,
    pb::QUEUE_COUNT,
    pb::QUEUE_CHAPTER_INDEX,
    pb::SHUFFLE_MODE,
    pb::REPEAT_MODE,
    pb::APP_NAME,
    pb::MEDIA_LIBRARY_UNIQUE_IDENTIFIER,
    pb::APPLE_MUSIC_RADIO_AD,
    pb::APPLE_MUSIC_RADIO_STATION_NAME,
    pb::PLAYBACK_SPEED,
    pb::SET_ELAPSED_TIME_AVAILABLE,
    pb::APP_BUNDLE_IDENTIFIER,
];

/// StartNowPlayingUpdates (0x5000): the attributes the device should report, each as an
/// empty parameter inside group 0 (media item) or 1 (playback).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StartNowPlayingUpdates {
    /// Media item attribute IDs ([`super::ids::media_item`]).
    pub media_item_attributes: Vec<u16>,
    /// Playback attribute IDs ([`super::ids::playback`]).
    pub playback_attributes: Vec<u16>,
}

impl StartNowPlayingUpdates {
    /// The standard request ([`STANDARD_MEDIA_ITEM_ATTRIBUTES`],
    /// [`STANDARD_PLAYBACK_ATTRIBUTES`]), without the artwork attribute (26) unless
    /// `artwork`.
    pub fn standard(artwork: bool) -> Self {
        let mut media_item_attributes = STANDARD_MEDIA_ITEM_ATTRIBUTES.to_vec();
        if !artwork {
            media_item_attributes.retain(|&id| id != mi::ARTWORK_FILE_TRANSFER_IDENTIFIER);
        }
        Self {
            media_item_attributes,
            playback_attributes: STANDARD_PLAYBACK_ATTRIBUTES.to_vec(),
        }
    }

    /// True if the artwork attribute (26) is requested.
    pub fn requests_artwork(&self) -> bool {
        self.media_item_attributes
            .contains(&mi::ARTWORK_FILE_TRANSFER_IDENTIFIER)
    }

    /// Builds the 0x5000 message. An empty list leaves its group out.
    pub fn to_message(&self) -> Result<Message, MessageError> {
        let mut params = Vec::new();
        for (group, ids) in [
            (np::MEDIA_ITEM_ATTRIBUTES, &self.media_item_attributes),
            (np::PLAYBACK_ATTRIBUTES, &self.playback_attributes),
        ] {
            if !ids.is_empty() {
                let flags: Vec<Param> = ids.iter().map(|&id| Param::none(id)).collect();
                params.push(Param::group(group, &flags)?);
            }
        }
        Ok(Message::new(msg::START_NOW_PLAYING_UPDATES, params))
    }

    /// Parses a 0x5000 message. Groups other than 0 and 1 are ignored.
    pub fn from_message(message: &Message) -> Result<Self, MessageError> {
        message.expect_id(msg::START_NOW_PLAYING_UPDATES)?;
        let ids = |group| -> Result<Vec<u16>, MessageError> {
            let mut out = Vec::new();
            for param in message.params_with_id(group) {
                out.extend(param.as_group()?.iter().map(|sub| sub.id));
            }
            Ok(out)
        };
        Ok(Self {
            media_item_attributes: ids(np::MEDIA_ITEM_ATTRIBUTES)?,
            playback_attributes: ids(np::PLAYBACK_ATTRIBUTES)?,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A real iPhone's 0x5001 with nothing playing, as captured on a head unit.
    /// Layout: group 0 = 1 title "", 4 duration 0, 6 album "", 12 artist "", 16 genre "",
    /// 18 composer "", 26 artwork transfer 0x80; group 1 = 0 stopped, 1 elapsed 0, 5 shuffle
    /// off, 6 repeat off, 7 app name "", 16 bundle "".
    const IDLE_CAPTURE: &str = concat!(
        "404000555001002a00000005000100000800040000000000050006000005000c0000",
        "0500100000050012000005001a8000250001000500000000080001000000000005",
        "000500000500060000050007000005001000",
    );

    #[test]
    fn parses_a_captured_idle_update_and_rebuilds_it_byte_for_byte() {
        let bytes = hex::decode(IDLE_CAPTURE).unwrap();
        let update = NowPlayingUpdate::from_message(&Message::decode(&bytes).unwrap()).unwrap();
        let empty = Some(String::new());
        assert_eq!(
            update.media_item,
            Some(MediaItemAttributes {
                title: empty.clone(),
                duration_ms: Some(0),
                album_title: empty.clone(),
                artist: empty.clone(),
                genre: empty.clone(),
                composer: empty.clone(),
                artwork_file_transfer_identifier: Some(0x80),
                ..MediaItemAttributes::default()
            })
        );
        assert_eq!(
            update.playback,
            Some(PlaybackAttributes {
                status: Some(PlaybackStatus::Stopped),
                elapsed_time_ms: Some(0),
                shuffle_mode: Some(ShuffleMode::Off),
                repeat_mode: Some(RepeatMode::Off),
                app_name: empty.clone(),
                app_bundle_identifier: empty,
                ..PlaybackAttributes::default()
            })
        );
        assert_eq!(
            update.to_message().unwrap().encode().unwrap().as_ref(),
            bytes.as_slice()
        );
    }

    fn playing() -> NowPlayingUpdate {
        NowPlayingUpdate {
            media_item: Some(MediaItemAttributes {
                persistent_identifier: Some(0x0011_2233_4455_6677),
                title: Some("Song".into()),
                duration_ms: Some(166_440),
                album_track_number: Some(3),
                is_liked: Some(true),
                artwork_file_transfer_identifier: Some(0x85),
                ..MediaItemAttributes::default()
            }),
            playback: Some(PlaybackAttributes {
                status: Some(PlaybackStatus::Playing),
                elapsed_time_ms: Some(1500),
                queue_index: Some(2),
                queue_count: Some(12),
                shuffle_mode: Some(ShuffleMode::Songs),
                repeat_mode: Some(RepeatMode::All),
                app_name: Some("Music".into()),
                playback_speed: Some(100),
                ..PlaybackAttributes::default()
            }),
            other: Vec::new(),
        }
    }

    #[test]
    fn builds_exact_bytes_and_round_trips() {
        let update = playing();
        let bytes = update.to_message().unwrap().encode().unwrap();
        assert_eq!(
            bytes.as_ref(),
            hex::decode(concat!(
                "404000725001",
                "00310000",                 // group 0
                "000c00000011223344556677", //   0 persistent id
                "0009000153",               //   1 "Song"
                "6f6e6700",
                "0008000400028a28",     //   4 166440 ms
                "000600070003",         //   7 track 3
                "0005001701",           //   23 liked
                "0005001a85",           //   26 artwork transfer 0x85
                "003b0001",             // group 1
                "0005000001",           //   0 playing
                "00080001000005dc",     //   1 1500 ms
                "0008000200000002",     //   2 queue index 2
                "000800030000000c",     //   3 queue count 12
                "0005000501",           //   5 shuffle songs
                "0005000602",           //   6 repeat all
                "000a00074d7573696300", //   7 "Music"
                "0006000c0064",         //   12 speed 100
            ))
            .unwrap()
        );
        let decoded = NowPlayingUpdate::from_message(&Message::decode(&bytes).unwrap());
        assert_eq!(decoded, Ok(update));
    }

    #[test]
    fn unknown_and_malformed_attributes_are_kept() {
        let message = Message::new(
            msg::NOW_PLAYING_UPDATE,
            vec![
                Param::group(
                    np::MEDIA_ITEM_ATTRIBUTES,
                    &[
                        Param::utf8(mi::TITLE, "T"),
                        // Duration with a 3-byte value: kept raw, the rest still parses.
                        Param::blob(mi::PLAYBACK_DURATION_MS, vec![1, 2, 3]),
                        Param::u8(20, 9),
                        // Flags may arrive empty.
                        Param::none(mi::IS_LIKE_SUPPORTED),
                    ],
                )
                .unwrap(),
                Param::u8(7, 1),
            ],
        );
        let update = NowPlayingUpdate::from_message(&message).unwrap();
        let item = update.media_item.unwrap();
        assert_eq!(item.title.as_deref(), Some("T"));
        assert_eq!(item.duration_ms, None);
        assert_eq!(item.is_like_supported, Some(true));
        assert_eq!(
            item.other,
            [
                Param::blob(mi::PLAYBACK_DURATION_MS, vec![1, 2, 3]),
                Param::u8(20, 9)
            ]
        );
        assert_eq!(update.other, [Param::u8(7, 1)]);
        // A group that does not parse as parameters is kept raw too.
        let broken = Message::new(
            msg::NOW_PLAYING_UPDATE,
            vec![Param::blob(np::PLAYBACK_ATTRIBUTES, vec![0, 9, 0])],
        );
        let update = NowPlayingUpdate::from_message(&broken).unwrap();
        assert_eq!(update.playback, None);
        assert_eq!(update.other.len(), 1);
        assert!(NowPlayingUpdate::from_message(&Message::new(0x5000, vec![])).is_err());
    }

    #[test]
    fn partial_updates_merge() {
        let mut state = playing();
        let update = NowPlayingUpdate {
            playback: Some(PlaybackAttributes {
                status: Some(PlaybackStatus::Paused),
                elapsed_time_ms: Some(9000),
                ..PlaybackAttributes::default()
            }),
            ..NowPlayingUpdate::default()
        };
        state.merge(&update);
        let playback = state.playback.as_ref().unwrap();
        assert_eq!(playback.status, Some(PlaybackStatus::Paused));
        assert_eq!(playback.elapsed_time_ms, Some(9000));
        assert_eq!(playback.app_name.as_deref(), Some("Music"), "kept");
        assert_eq!(
            state.media_item.as_ref().unwrap().title.as_deref(),
            Some("Song")
        );
        let mut empty = NowPlayingUpdate::default();
        assert!(empty.is_empty());
        empty.merge(&state);
        assert_eq!(empty, state);
    }

    #[test]
    fn a_newer_title_replaces_one_kept_raw_and_the_reverse() {
        let raw_title = hex::decode(concat!(
            "4040000f5001", // header, length 15
            "00090000",     // group 0
            "00050001ff",   //   1 title, not UTF-8: kept raw
        ))
        .unwrap();
        let song = hex::decode(concat!(
            "404000135001",       // header, length 19
            "000d0000",           // group 0
            "00090001536f6e6700", //   1 "Song"
        ))
        .unwrap();
        let decode =
            |bytes: &[u8]| NowPlayingUpdate::from_message(&Message::decode(bytes).unwrap());
        let mut state = decode(&raw_title).unwrap();
        assert_eq!(
            state.media_item.as_ref().unwrap().other,
            [Param::blob(mi::TITLE, vec![0xFF])]
        );
        state.merge(&decode(&song).unwrap());
        assert_eq!(state, decode(&song).unwrap(), "the raw title is gone");
        assert_eq!(state.to_message().unwrap().encode().unwrap(), song);
        state.merge(&decode(&raw_title).unwrap());
        assert_eq!(state, decode(&raw_title).unwrap(), "\"Song\" is gone");
        assert_eq!(state.to_message().unwrap().encode().unwrap(), raw_title);
    }

    #[test]
    fn a_group_that_does_not_parse_replaces_the_group_and_a_parsed_one_replaces_it() {
        let decode = |hex: &str| {
            NowPlayingUpdate::from_message(&Message::decode(&hex::decode(hex).unwrap()).unwrap())
                .unwrap()
        };
        let mut state = playing();
        // Group 1 whose data is not a parameter list: the group it carried is unknown, so
        // none of the playback attributes held so far stays; the media item does.
        state.merge(&decode(concat!("4040000d5001", "00070001000900")));
        assert_eq!(state.playback, None);
        assert_eq!(
            state.other,
            [Param::blob(np::PLAYBACK_ATTRIBUTES, vec![0, 9, 0])]
        );
        assert_eq!(state.media_item, playing().media_item);
        // A playback group that parses replaces the raw copy.
        state.merge(&decode(concat!("4040000f5001", "00090001", "0005000002")));
        assert_eq!(state.other, []);
        assert_eq!(
            state.playback,
            Some(PlaybackAttributes {
                status: Some(PlaybackStatus::Paused),
                ..PlaybackAttributes::default()
            })
        );
    }

    #[test]
    fn a_title_padded_with_nuls_ends_at_the_first() {
        let padded = hex::decode(concat!(
            "404000145001",         // header, length 20
            "000e0000",             // group 0
            "000a0001536f6e670000", //   1 "Song" and two NULs
        ))
        .unwrap();
        let update = NowPlayingUpdate::from_message(&Message::decode(&padded).unwrap()).unwrap();
        let item = update.media_item.as_ref().unwrap();
        assert_eq!(item.title.as_deref(), Some("Song"));
        assert_eq!(item.other, []);
        // Encodes again, with one terminator.
        assert_eq!(
            update.to_message().unwrap().encode().unwrap().as_ref(),
            hex::decode(concat!("404000135001", "000d0000", "00090001536f6e6700")).unwrap()
        );
    }

    #[test]
    fn start_request_bytes() {
        // A request for media 1, 4, 6, 12, 26 and playback 0, 1, 2, 3, 7.
        let start = StartNowPlayingUpdates {
            media_item_attributes: vec![1, 4, 6, 12, 26],
            playback_attributes: vec![0, 1, 2, 3, 7],
        };
        let bytes = start.to_message().unwrap().encode().unwrap();
        assert_eq!(
            bytes.as_ref(),
            hex::decode(concat!(
                "404000365000",
                "00180000",
                "0004000100040004000400060004000c0004001a",
                "00180001",
                "00040000000400010004000200040003",
                "00040007",
            ))
            .unwrap()
        );
        assert_eq!(
            StartNowPlayingUpdates::from_message(&Message::decode(&bytes).unwrap()),
            Ok(start)
        );
    }

    #[test]
    fn standard_request() {
        let with_artwork = StartNowPlayingUpdates::standard(true);
        assert_eq!(
            with_artwork.media_item_attributes,
            [
                0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 16, 18, 19, 21, 22, 23, 24, 26,
                27
            ]
        );
        assert!(with_artwork.requests_artwork());
        assert_eq!(
            with_artwork.playback_attributes,
            [0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 12, 13, 16]
        );
        let without = StartNowPlayingUpdates::standard(false);
        assert!(!without.requests_artwork());
        assert_eq!(without.media_item_attributes.len(), 23);
    }

    #[test]
    fn set_now_playing_information_bytes() {
        let seek = SetNowPlayingInformation {
            elapsed_time_ms: Some(200_000),
            ..SetNowPlayingInformation::default()
        };
        let bytes = seek.to_message().unwrap().encode().unwrap();
        assert_eq!(
            bytes.as_ref(),
            hex::decode(concat!("4040000e5003", "0008000000030d40")).unwrap()
        );
    }
}
