//! What keeping the metadata document costs in a session's steady state: each round is what
//! an iPhone sends in about a second while it plays music and navigates (a Now Playing
//! update, a route guidance update with the distances moving on) plus a repeated
//! `modesChanged`, applied the way the receivers apply them, on a document that already
//! holds everything a session reports and a full event log.
//!
//! ```sh
//! cargo run --release -p carplay-metadata --example publish_cost -- 20000
//! cargo run --release -p carplay-metadata --example publish_cost -- 20000 --subscribed
//! ```
//!
//! `--subscribed` keeps a snapshot subscriber (the Linux preview page, the Android app). The
//! time per round is printed; for instruction counts run it under `valgrind --tool=callgrind`
//! (most of the total is the rounds once their number is large).

use std::time::Instant;

use carplay_iap2::accessory::AccessoryEvent;
use carplay_iap2::control::calls::{CallStateUpdate, CallStatus, CommunicationsUpdate};
use carplay_iap2::control::power::PowerUpdate;
use carplay_iap2::device::{
    sample_lane_guidance, sample_maneuvers, sample_now_playing, sample_route_guidance,
};
use carplay_metadata::{Metadata, Reported, dictionary_to_json};
use serde_json::json;

/// An iPhone's repeated resource and app-state report, as a plist dictionary.
fn modes() -> plist::Dictionary {
    let entry = |pairs: &[(&str, i64)]| {
        let mut d = plist::Dictionary::new();
        for (key, value) in pairs {
            d.insert((*key).into(), plist::Value::Integer((*value).into()));
        }
        plist::Value::Dictionary(d)
    };
    let mut modes = plist::Dictionary::new();
    modes.insert(
        "resources".into(),
        plist::Value::Array(vec![
            entry(&[("resourceID", 1), ("entity", 1), ("permanentEntity", 1)]),
            entry(&[("resourceID", 2), ("entity", 1), ("permanentEntity", 1)]),
        ]),
    );
    modes.insert(
        "appStates".into(),
        plist::Value::Array(vec![
            entry(&[("appStateID", 2), ("entity", 0)]),
            entry(&[("appStateID", 3), ("entity", 1)]),
            entry(&[("appStateID", 1), ("speechMode", -1)]),
        ]),
    );
    modes
}

/// A document as a session leaves it: the receiver, the phone, its streams, everything the
/// iAP2 link reports, and a full log.
fn session_document(metadata: &Metadata, reported: &mut Reported) {
    metadata.set(
        "receiver",
        json!({ "name": "CarPlay-7K2QX", "width": 1280, "height": 720, "fps": 60 }),
    );
    metadata.set("session", json!({ "id": 1, "peer": "10.122.81.20:52814" }));
    metadata.set(
        "phone",
        json!({
            "name": "Anna's iPhone",
            "model": "iPhone17,1",
            "osVersion": "26.1",
            "sourceVersion": "950.7.1",
            "bluetoothAddress": "AA:BB:CC:DD:EE:01",
        }),
    );
    metadata.set("video", json!({ "codec": "H264" }));
    metadata.merge(
        "audio",
        json!({ "1": { "type": 96, "audioType": "media", "format": "AacLc48k", "microphone": false } }),
    );
    metadata.merge(
        "device",
        json!({ "name": "Anna's iPhone", "language": "en", "wirelessCarPlay": true }),
    );
    let mut events = vec![
        AccessoryEvent::NowPlaying(sample_now_playing()),
        AccessoryEvent::RouteGuidance(sample_route_guidance()),
    ];
    events.extend(
        sample_maneuvers()
            .into_iter()
            .map(AccessoryEvent::RouteGuidanceManeuver),
    );
    events.push(AccessoryEvent::LaneGuidance(sample_lane_guidance()));
    events.push(AccessoryEvent::CallState(CallStateUpdate {
        display_name: Some("Alex".into()),
        status: Some(CallStatus::Active),
        call_uuid: Some("00000000-0000-0000-0000-0000000000C1".into()),
        ..CallStateUpdate::default()
    }));
    events.push(AccessoryEvent::Communications(CommunicationsUpdate {
        signal_strength: Some(4),
        carrier_name: Some("Carrier".into()),
        ..CommunicationsUpdate::default()
    }));
    events.push(AccessoryEvent::Power(PowerUpdate {
        battery_charge_level: Some(87),
        ..PowerUpdate::default()
    }));
    for event in &events {
        reported.apply(event, metadata);
    }
    let modes = dictionary_to_json(&modes());
    for _ in 0..50 {
        metadata.log("session", "modesChanged", modes.clone());
    }
    metadata.set("modes", modes);
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let rounds: u32 = args
        .iter()
        .find(|a| !a.starts_with("--"))
        .and_then(|a| a.parse().ok())
        .unwrap_or(10_000);
    let subscribed = args.iter().any(|a| a == "--subscribed");

    let metadata = Metadata::new();
    let subscriber = subscribed.then(|| metadata.subscribe());
    let mut reported = Reported::default();
    session_document(&metadata, &mut reported);

    let modes = modes();
    let mut now_playing = sample_now_playing();
    now_playing.media_item = None;
    let mut route = sample_route_guidance();
    let started = Instant::now();
    for round in 0..rounds {
        // About a second of a session: the song and the drive move on.
        if let Some(playback) = now_playing.playback.as_mut() {
            playback.elapsed_time_ms = Some(round.wrapping_mul(1000));
        }
        reported.apply(&AccessoryEvent::NowPlaying(now_playing.clone()), &metadata);
        route.distance_remaining = Some(12_000u32.saturating_sub(round % 12_000));
        route.time_remaining_to_destination = Some(1_800u64.saturating_sub(u64::from(round)));
        reported.apply(&AccessoryEvent::RouteGuidance(route.clone()), &metadata);
        // As the receivers record `modesChanged`.
        let json = dictionary_to_json(&modes);
        metadata.log("session", "modesChanged", json.clone());
        metadata.set("modes", json);
    }
    let took = started.elapsed();
    let document = metadata.subscribe().borrow().len();
    println!(
        "{rounds} rounds in {took:?}: {:?} a round ({} subscriber, document {document} bytes)",
        took / rounds.max(1),
        if subscriber.is_some() { "with a" } else { "no" },
    );
}
