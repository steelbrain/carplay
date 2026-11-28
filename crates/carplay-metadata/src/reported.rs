//! What the phone reports over iAP2 after the bootstrap (Now Playing, route guidance,
//! calls, communications, power), kept as one merged state and published to the metadata
//! document.
//!
//! iOS sends only the attributes that changed, so every update is merged into the current
//! state, which is published whole. The state is shared by the Bluetooth link and the
//! session's tunnel, since the phone moves from one to the other.
//!
//! Sections written: `nowPlaying` (`mediaItem`, `playback`, and `elapsedTimeReports`, which
//! counts the updates that carried `playback.elapsedTimeMs`), `navigation` (the route, the
//! maneuvers to show now and the lanes for the current junction), `calls` (calls that have
//! not ended), `communications` and `power`; artwork goes through
//! [`Metadata::set_artwork`] and stays until another item plays.

use std::collections::BTreeMap;

use carplay_iap2::accessory::{AccessoryEvent, ROUTE_GUIDANCE_STORAGE_CAPACITY};
use carplay_iap2::control::Param;
use carplay_iap2::control::calls::{CallStateUpdate, CallStatus, CommunicationsUpdate};
use carplay_iap2::control::ids::{
    call_state as cs, lane_guidance as lg, route_guidance_maneuver as rgm,
};
use carplay_iap2::control::now_playing::NowPlayingUpdate;
use carplay_iap2::control::power::PowerUpdate;
use carplay_iap2::control::route_guidance::{
    LaneGuidanceInformation, RouteGuidanceManeuverUpdate, RouteGuidanceState, RouteGuidanceUpdate,
};
use serde_json::{Value, json};
use tracing::debug;

use crate::Metadata;

/// Sections this module writes, for clearing when the phone goes away.
pub const SECTIONS: &[&str] = &[
    "nowPlaying",
    "navigation",
    "calls",
    "communications",
    "power",
];

/// Maneuvers shown when the phone has not said which ones are current.
const FALLBACK_MANEUVERS: usize = 3;

/// The merged state.
#[derive(Debug, Default)]
pub struct Reported {
    now_playing: NowPlayingUpdate,
    /// Updates that carried the elapsed time. It is as of its update, and an update can
    /// repeat the last value (a track started again at 0 s), so a page that runs the time
    /// on needs this to see that one came.
    elapsed_reports: u64,
    /// The transfer that carried the artwork in the document.
    artwork: Option<u8>,
    route: RouteGuidanceUpdate,
    maneuvers: BTreeMap<u16, RouteGuidanceManeuverUpdate>,
    lanes: BTreeMap<u16, LaneGuidanceInformation>,
    /// Keyed by call UUID.
    calls: BTreeMap<String, CallStateUpdate>,
    communications: CommunicationsUpdate,
    power: PowerUpdate,
}

/// Keeps the entries in `first..count` (either bound may be unknown), then at most the
/// declared storage capacity, dropping the lowest indices.
fn retain_window<T>(entries: &mut BTreeMap<u16, T>, first: Option<u16>, count: Option<u16>) {
    entries.retain(|index, _| {
        first.is_none_or(|first| *index >= first) && count.is_none_or(|count| *index < count)
    });
    while entries.len() > usize::from(ROUTE_GUIDANCE_STORAGE_CAPACITY) {
        entries.pop_first();
    }
}

fn to_json<T: serde::Serialize>(value: &T) -> Value {
    serde_json::to_value(value).unwrap_or(Value::Null)
}

/// Logs an update left out for want of its key, parameter `key` (the caller logs the
/// update itself).
fn unkeyed(kind: &str, other: &[Param], key: u16) {
    if let Some(raw) = other.iter().find(|param| param.id == key) {
        debug!(kind, key = ?raw.data, "left out an update whose key did not parse");
    } else {
        debug!(kind, "left out an update without its key");
    }
}

impl Reported {
    /// Merges `event` if it is one of the reported families and publishes the affected
    /// section. Returns whether it was one.
    pub fn apply(&mut self, event: &AccessoryEvent, metadata: &Metadata) -> bool {
        match event {
            AccessoryEvent::NowPlaying(update) => {
                // A new item replaces the old one: attributes the new item lacks are absent
                // from the update, not cleared.
                let new_item = update
                    .media_item
                    .as_ref()
                    .and_then(|item| item.persistent_identifier)
                    .is_some_and(|id| {
                        self.now_playing
                            .media_item
                            .as_ref()
                            .and_then(|item| item.persistent_identifier)
                            != Some(id)
                    });
                if new_item {
                    self.now_playing.media_item = None;
                }
                self.now_playing.merge(update);
                // The artwork follows the update that names its transfer, so once another
                // item plays, the image is the last item's and goes (unless the new item
                // names that transfer). A new transfer for the same item (the phone moved to
                // another link, say) keeps the item's picture until the next one arrives.
                if new_item && self.artwork.is_some() && self.artwork != self.current_artwork() {
                    self.artwork = None;
                    metadata.clear_artwork();
                }
                if update
                    .playback
                    .as_ref()
                    .is_some_and(|playback| playback.elapsed_time_ms.is_some())
                {
                    self.elapsed_reports += 1;
                }
                let mut section = to_json(&self.now_playing);
                section["elapsedTimeReports"] = self.elapsed_reports.into();
                metadata.set("nowPlaying", section);
            }
            AccessoryEvent::NowPlayingArtwork { transfer_id, data } => {
                let expected = self.current_artwork();
                self.artwork = Some(*transfer_id);
                metadata.set_artwork(
                    data.clone(),
                    json!({ "transferId": transfer_id, "forCurrentItem": expected == Some(*transfer_id) }),
                );
            }
            AccessoryEvent::RouteGuidance(update) => {
                self.route.merge(update);
                if update.state == Some(RouteGuidanceState::NoRoute) {
                    self.maneuvers.clear();
                    self.lanes.clear();
                }
                self.prune();
                self.publish_navigation(metadata);
            }
            // Maneuvers, lanes and calls are keyed by their index or UUID.
            // An update without it (absent, or kept raw because it did not
            // parse) names no entry, so it is left out rather than merged into one.
            AccessoryEvent::RouteGuidanceManeuver(update) => {
                let Some(index) = update.index else {
                    unkeyed("route guidance maneuver", &update.other, rgm::INDEX);
                    return true;
                };
                self.maneuvers.entry(index).or_default().merge(update);
                self.prune();
                self.publish_navigation(metadata);
            }
            AccessoryEvent::LaneGuidance(info) => {
                let Some(index) = info.index else {
                    unkeyed("lane guidance", &info.other, lg::INDEX);
                    return true;
                };
                self.lanes.insert(index, info.clone());
                self.prune();
                self.publish_navigation(metadata);
            }
            AccessoryEvent::CallState(update) => {
                // Not matched by number or name either: those need not be unique (call
                // waiting from the same number, two withheld numbers). The only UUID-less
                // update seen is an idle answer, a status of 0 alone, which names no call.
                let Some(key) = &update.call_uuid else {
                    unkeyed("call state", &update.other, cs::CALL_UUID);
                    return true;
                };
                if update.status == Some(CallStatus::Disconnected) {
                    self.calls.remove(key);
                } else {
                    self.calls.entry(key.clone()).or_default().merge(update);
                }
                let calls: Vec<Value> = self.calls.values().map(to_json).collect();
                metadata.set(
                    "calls",
                    if calls.is_empty() {
                        Value::Null
                    } else {
                        Value::Array(calls)
                    },
                );
            }
            AccessoryEvent::Communications(update) => {
                self.communications.merge(update);
                metadata.set("communications", to_json(&self.communications));
            }
            AccessoryEvent::Power(update) => {
                self.power.merge(update);
                metadata.set("power", to_json(&self.power));
            }
            _ => return false,
        }
        true
    }

    /// The transfer the current item names for its artwork.
    fn current_artwork(&self) -> Option<u8> {
        self.now_playing
            .media_item
            .as_ref()
            .and_then(|item| item.artwork_file_transfer_identifier)
    }

    /// Drops maneuvers and lanes the phone is done with: maneuvers before the first current
    /// one or at or past the maneuver count, and lane entries before the current lane index
    /// or at or past the lane count (lanes have their own index space). The phone never
    /// resends an entry, so nothing else is dropped until a map holds more than the capacity
    /// the accessory declared; then the lowest indices go first.
    fn prune(&mut self) {
        let route = &self.route;
        let first = route
            .current_maneuver_list
            .as_ref()
            .and_then(|list| list.first().copied());
        retain_window(&mut self.maneuvers, first, route.maneuver_count);
        retain_window(
            &mut self.lanes,
            route.lane_guidance_index,
            route.lane_guidance_total_count,
        );
    }

    /// `navigation`: the route attributes, the maneuvers the phone says are current (or
    /// the first few), and the lanes for the junction it is showing.
    fn publish_navigation(&self, metadata: &Metadata) {
        if self.route == RouteGuidanceUpdate::default() && self.maneuvers.is_empty() {
            metadata.set("navigation", Value::Null);
            return;
        }
        let current: Vec<&RouteGuidanceManeuverUpdate> = match &self.route.current_maneuver_list {
            Some(list) if !list.is_empty() => {
                list.iter().filter_map(|i| self.maneuvers.get(i)).collect()
            }
            _ => self.maneuvers.values().take(FALLBACK_MANEUVERS).collect(),
        };
        let lanes = self
            .route
            .lane_guidance_showing
            .unwrap_or(true)
            .then(|| {
                self.route
                    .lane_guidance_index
                    .and_then(|i| self.lanes.get(&i))
            })
            .flatten();
        let mut document = json!({
            "route": to_json(&self.route),
            "maneuvers": current.iter().map(to_json).collect::<Vec<_>>(),
            "knownManeuvers": self.maneuvers.len(),
        });
        if let Some(lanes) = lanes {
            document["lanes"] = to_json(lanes);
        }
        metadata.set("navigation", document);
    }
}

/// A one-line description of an event for logs, without payload bytes (artwork and other
/// files can be hundreds of kilobytes).
pub fn summary(event: &AccessoryEvent) -> String {
    match event {
        AccessoryEvent::NowPlayingArtwork { transfer_id, data } => {
            format!(
                "NowPlayingArtwork {{ transfer_id: {transfer_id}, {} bytes }}",
                data.len()
            )
        }
        AccessoryEvent::FileReceived {
            transfer_id,
            file_type,
            data,
        } => format!(
            "FileReceived {{ transfer_id: {transfer_id}, file_type: {file_type:?}, {} bytes }}",
            data.len()
        ),
        other => format!("{other:?}"),
    }
}

#[cfg(test)]
mod tests {
    use bytes::Bytes;
    use carplay_iap2::control::now_playing::{
        MediaItemAttributes, PlaybackAttributes, PlaybackStatus,
    };

    use super::*;

    fn doc(metadata: &Metadata) -> Value {
        serde_json::from_str(&metadata.subscribe().borrow()).unwrap()
    }

    fn item(id: u64, title: &str, album: Option<&str>) -> AccessoryEvent {
        AccessoryEvent::NowPlaying(NowPlayingUpdate {
            media_item: Some(MediaItemAttributes {
                persistent_identifier: Some(id),
                title: Some(title.into()),
                album_title: album.map(Into::into),
                ..MediaItemAttributes::default()
            }),
            ..NowPlayingUpdate::default()
        })
    }

    #[test]
    fn now_playing_merges_and_a_new_item_replaces_the_old() {
        let metadata = Metadata::new();
        let mut reported = Reported::default();
        assert!(reported.apply(&item(1, "One", Some("Album")), &metadata));
        reported.apply(
            &AccessoryEvent::NowPlaying(NowPlayingUpdate {
                playback: Some(PlaybackAttributes {
                    elapsed_time_ms: Some(1500),
                    app_name: Some("Music".into()),
                    ..PlaybackAttributes::default()
                }),
                ..NowPlayingUpdate::default()
            }),
            &metadata,
        );
        let np = &doc(&metadata)["nowPlaying"];
        assert_eq!(np["mediaItem"]["title"], "One");
        assert_eq!(np["mediaItem"]["albumTitle"], "Album");
        assert_eq!(np["playback"]["elapsedTimeMs"], 1500);
        // The next track has no album: the old album must not linger.
        reported.apply(&item(2, "Two", None), &metadata);
        let np = &doc(&metadata)["nowPlaying"];
        assert_eq!(np["mediaItem"]["title"], "Two");
        assert!(np["mediaItem"].get("albumTitle").is_none());
        assert_eq!(np["playback"]["appName"], "Music");

        reported.apply(
            &AccessoryEvent::NowPlayingArtwork {
                transfer_id: 7,
                data: Bytes::from_static(&[0xFF, 0xD8, 0xFF]),
            },
            &metadata,
        );
        assert_eq!(doc(&metadata)["artwork"]["transferId"], 7);
        assert!(metadata.artwork().borrow().is_some());
    }

    fn playback(status: PlaybackStatus, elapsed_ms: u32) -> AccessoryEvent {
        AccessoryEvent::NowPlaying(NowPlayingUpdate {
            playback: Some(PlaybackAttributes {
                status: Some(status),
                elapsed_time_ms: Some(elapsed_ms),
                ..PlaybackAttributes::default()
            }),
            ..NowPlayingUpdate::default()
        })
    }

    #[test]
    fn a_repeated_elapsed_time_is_a_new_report() {
        let metadata = Metadata::new();
        let mut reported = Reported::default();
        reported.apply(&item(1, "One", None), &metadata);
        reported.apply(&playback(PlaybackStatus::Playing, 0), &metadata);
        let first = doc(&metadata)["nowPlaying"].clone();
        // The same track starts again at 0 s: the elapsed time is as of this update, so the
        // section must show that it came, though no attribute changed.
        reported.apply(&playback(PlaybackStatus::Playing, 0), &metadata);
        let again = doc(&metadata)["nowPlaying"].clone();
        assert_ne!(first, again);
        assert_eq!(again["playback"]["elapsedTimeMs"], 0);
        // Updates without the elapsed time leave the marker alone.
        reported.apply(&item(1, "One", Some("Album")), &metadata);
        let other = &doc(&metadata)["nowPlaying"];
        assert_eq!(other["elapsedTimeReports"], again["elapsedTimeReports"]);
    }

    fn artwork_id(id: u64, transfer: u8) -> AccessoryEvent {
        AccessoryEvent::NowPlaying(NowPlayingUpdate {
            media_item: Some(MediaItemAttributes {
                persistent_identifier: Some(id),
                artwork_file_transfer_identifier: Some(transfer),
                ..MediaItemAttributes::default()
            }),
            ..NowPlayingUpdate::default()
        })
    }

    fn artwork(transfer_id: u8) -> AccessoryEvent {
        AccessoryEvent::NowPlayingArtwork {
            transfer_id,
            data: Bytes::from_static(&[0xFF, 0xD8, 0xFF]),
        }
    }

    #[test]
    fn artwork_goes_with_its_item() {
        let metadata = Metadata::new();
        let mut reported = Reported::default();
        reported.apply(&artwork_id(1, 5), &metadata);
        reported.apply(&artwork(5), &metadata);
        assert_eq!(doc(&metadata)["artwork"]["forCurrentItem"], true);
        // Other updates of the same item keep it, a new transfer for it too (until that
        // transfer arrives).
        reported.apply(&playback(PlaybackStatus::Paused, 1000), &metadata);
        reported.apply(&item(1, "One", None), &metadata);
        reported.apply(&artwork_id(1, 9), &metadata);
        assert_eq!(doc(&metadata)["artwork"]["transferId"], 5);
        assert!(metadata.artwork().borrow().is_some());

        // The next item: the image shown is the last item's.
        reported.apply(&artwork_id(2, 6), &metadata);
        assert!(doc(&metadata).get("artwork").is_none());
        assert!(metadata.artwork().borrow().is_none());
        reported.apply(&artwork(6), &metadata);
        assert_eq!(doc(&metadata)["artwork"]["forCurrentItem"], true);

        // A new item without artwork leaves nothing shown either.
        reported.apply(&item(3, "Three", None), &metadata);
        assert!(doc(&metadata).get("artwork").is_none());
        assert!(metadata.artwork().borrow().is_none());
    }

    #[test]
    fn navigation_shows_current_maneuvers_and_clears_without_a_route() {
        let metadata = Metadata::new();
        let mut reported = Reported::default();
        for (index, text) in [(0u16, "Head north"), (1, "Turn right"), (2, "Arrive")] {
            reported.apply(
                &AccessoryEvent::RouteGuidanceManeuver(RouteGuidanceManeuverUpdate {
                    index: Some(index),
                    description: Some(text.into()),
                    ..RouteGuidanceManeuverUpdate::default()
                }),
                &metadata,
            );
        }
        reported.apply(
            &AccessoryEvent::RouteGuidance(RouteGuidanceUpdate {
                state: Some(RouteGuidanceState::Active),
                current_maneuver_list: Some(vec![1]),
                distance_to_next_maneuver_display: Some("200".into()),
                ..RouteGuidanceUpdate::default()
            }),
            &metadata,
        );
        let nav = &doc(&metadata)["navigation"];
        assert_eq!(nav["maneuvers"][0]["description"], "Turn right");
        assert_eq!(nav["maneuvers"].as_array().unwrap().len(), 1);
        assert_eq!(nav["route"]["distanceToNextManeuverDisplay"], "200");
        // Maneuver 0 is behind the current one, so it is gone.
        assert_eq!(nav["knownManeuvers"], 2);

        reported.apply(
            &AccessoryEvent::RouteGuidance(RouteGuidanceUpdate {
                state: Some(RouteGuidanceState::NoRoute),
                ..RouteGuidanceUpdate::default()
            }),
            &metadata,
        );
        assert_eq!(doc(&metadata)["navigation"]["knownManeuvers"], 0);
    }

    #[test]
    fn maneuvers_the_phone_is_done_with_are_dropped() {
        let metadata = Metadata::new();
        let mut reported = Reported::default();
        let maneuver = |index: u16| {
            AccessoryEvent::RouteGuidanceManeuver(RouteGuidanceManeuverUpdate {
                index: Some(index),
                ..RouteGuidanceManeuverUpdate::default()
            })
        };
        let route = |current: Vec<u16>, count: u16| {
            AccessoryEvent::RouteGuidance(RouteGuidanceUpdate {
                state: Some(RouteGuidanceState::Active),
                current_maneuver_list: Some(current),
                maneuver_count: Some(count),
                ..RouteGuidanceUpdate::default()
            })
        };
        for index in 0..5 {
            reported.apply(&maneuver(index), &metadata);
        }
        reported.apply(&route(vec![2, 3], 5), &metadata);
        assert_eq!(
            reported.maneuvers.keys().copied().collect::<Vec<_>>(),
            [2, 3, 4]
        );
        // A shorter route after a recalculation drops the indices past its end.
        reported.apply(&route(vec![2], 4), &metadata);
        assert_eq!(
            reported.maneuvers.keys().copied().collect::<Vec<_>>(),
            [2, 3]
        );
        assert_eq!(doc(&metadata)["navigation"]["knownManeuvers"], 2);

        // Without a current list or count, the map is still capped.
        let mut reported = Reported::default();
        for index in 0..=ROUTE_GUIDANCE_STORAGE_CAPACITY {
            reported.apply(&maneuver(index), &metadata);
        }
        assert_eq!(
            reported.maneuvers.len(),
            usize::from(ROUTE_GUIDANCE_STORAGE_CAPACITY)
        );
        assert_eq!(reported.maneuvers.keys().next(), Some(&1));
    }

    #[test]
    fn ended_calls_disappear() {
        let metadata = Metadata::new();
        let mut reported = Reported::default();
        let call = |status| {
            AccessoryEvent::CallState(CallStateUpdate {
                call_uuid: Some("A".into()),
                display_name: Some("Sam".into()),
                status: Some(status),
                ..CallStateUpdate::default()
            })
        };
        reported.apply(&call(CallStatus::Ringing), &metadata);
        assert_eq!(doc(&metadata)["calls"][0]["displayName"], "Sam");
        reported.apply(&call(CallStatus::Disconnected), &metadata);
        assert!(doc(&metadata).get("calls").is_none());
        assert!(!reported.apply(&AccessoryEvent::IdentificationAccepted, &metadata));
    }

    /// Maneuvers, lanes and calls are keyed by their index or UUID; an update without one
    /// (absent, or kept raw because it did not parse) names no entry, so it changes none.
    #[test]
    fn updates_without_a_key_change_nothing() {
        let metadata = Metadata::new();
        let mut reported = Reported::default();
        reported.apply(
            &AccessoryEvent::RouteGuidanceManeuver(RouteGuidanceManeuverUpdate {
                index: Some(0),
                description: Some("Head north".into()),
                ..RouteGuidanceManeuverUpdate::default()
            }),
            &metadata,
        );
        reported.apply(
            &AccessoryEvent::LaneGuidance(LaneGuidanceInformation {
                index: Some(0),
                description: Some("Keep left".into()),
                ..LaneGuidanceInformation::default()
            }),
            &metadata,
        );
        reported.apply(
            &AccessoryEvent::RouteGuidance(RouteGuidanceUpdate {
                lane_guidance_index: Some(0),
                ..RouteGuidanceUpdate::default()
            }),
            &metadata,
        );
        reported.apply(
            &AccessoryEvent::CallState(CallStateUpdate {
                call_uuid: Some("A".into()),
                display_name: Some("Sam".into()),
                status: Some(CallStatus::Active),
                ..CallStateUpdate::default()
            }),
            &metadata,
        );
        let before = doc(&metadata);
        assert_eq!(before["navigation"]["lanes"]["description"], "Keep left");

        // A three-byte index is not a u16, and 0xFF is not UTF-8: both stay raw.
        let bad_index = |id| Param::blob(id, vec![0, 0, 1]);
        let bad_uuid = Param::blob(cs::CALL_UUID, vec![0xFF, 0x00]);
        let maneuver = |params: &[Param]| {
            AccessoryEvent::RouteGuidanceManeuver(RouteGuidanceManeuverUpdate::from_params(params))
        };
        let lane = |params: &[Param]| {
            AccessoryEvent::LaneGuidance(LaneGuidanceInformation::from_params(params))
        };
        let call =
            |params: &[Param]| AccessoryEvent::CallState(CallStateUpdate::from_params(params));
        let turn = Param::utf8(rgm::DESCRIPTION, "Turn left");
        let lanes = Param::utf8(lg::DESCRIPTION, "Keep right");
        let name = Param::utf8(cs::DISPLAY_NAME, "Other");
        for event in [
            maneuver(&[bad_index(rgm::INDEX), turn.clone()]),
            maneuver(std::slice::from_ref(&turn)),
            lane(&[bad_index(lg::INDEX), lanes.clone()]),
            lane(std::slice::from_ref(&lanes)),
            call(&[bad_uuid.clone(), name.clone(), Param::u8(cs::STATUS, 2)]),
            call(&[name, Param::u8(cs::STATUS, 2)]),
            call(&[bad_uuid, Param::u8(cs::STATUS, 0)]),
            // An idle answer: a status of 0 and nothing else.
            call(&[Param::u8(cs::STATUS, 0)]),
        ] {
            assert!(reported.apply(&event, &metadata), "{event:?}");
            let after = doc(&metadata);
            assert_eq!(after["navigation"], before["navigation"], "{event:?}");
            assert_eq!(after["calls"], before["calls"], "{event:?}");
        }
        assert_eq!(reported.maneuvers.len(), 1);
        assert_eq!(reported.maneuvers[&0].index, Some(0));
        assert_eq!(reported.maneuvers[&0].other, []);
        assert_eq!(reported.lanes[&0].index, Some(0));
        assert_eq!(reported.calls.keys().collect::<Vec<_>>(), ["A"]);
    }

    #[test]
    fn summaries_leave_out_payloads() {
        let event = AccessoryEvent::NowPlayingArtwork {
            transfer_id: 3,
            data: Bytes::from(vec![0u8; 100_000]),
        };
        assert_eq!(
            summary(&event),
            "NowPlayingArtwork { transfer_id: 3, 100000 bytes }"
        );
    }
}
