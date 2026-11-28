//! Everything the phone reports besides video and audio, gathered into one JSON document:
//! phone details, resource ownership (`modesChanged`), audio streams, and the iAP2
//! metadata (now playing, route guidance, calls). The Linux receiver's preview page and the
//! Android app show it.
//!
//! Each update replaces or merges one top-level section and bumps `version`; the most
//! recent raw events are kept in `log`. Album artwork is kept apart, as bytes.

use std::collections::VecDeque;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{SystemTime, UNIX_EPOCH};

use bytes::Bytes;
use serde_json::{Map, Value};
use tokio::sync::watch;

/// Raw events kept in the log.
const LOG_LEN: usize = 50;

/// Album artwork as the phone sent it.
#[derive(Debug, Clone)]
pub struct Artwork {
    /// Increments with every new image.
    pub version: u64,
    /// Image bytes.
    pub data: Bytes,
    /// `image/jpeg`, `image/png` or `application/octet-stream`.
    pub content_type: &'static str,
}

/// The metadata document; cheap to clone, every clone updates the same document.
#[derive(Debug, Clone)]
pub struct Metadata {
    inner: Arc<Inner>,
}

#[derive(Debug)]
struct Inner {
    state: Mutex<State>,
    snapshots: watch::Sender<Arc<str>>,
    artwork: watch::Sender<Option<Artwork>>,
}

#[derive(Debug, Default)]
struct State {
    version: u64,
    /// The last artwork's version; a clear does not reset it.
    artwork_version: u64,
    sections: Map<String, Value>,
    log: VecDeque<Value>,
    /// Changed since the last snapshot: nobody was subscribed, so the snapshot waits for
    /// the next [`Metadata::subscribe`] (the Linux receiver has none without its preview page).
    unpublished: bool,
}

impl Default for Metadata {
    fn default() -> Self {
        Self::new()
    }
}

impl Metadata {
    /// An empty document.
    pub fn new() -> Self {
        let (snapshots, _) = watch::channel(Arc::from("{\"version\":0}"));
        let (artwork, _) = watch::channel(None);
        Self {
            inner: Arc::new(Inner {
                state: Mutex::new(State::default()),
                snapshots,
                artwork,
            }),
        }
    }

    fn state(&self) -> MutexGuard<'_, State> {
        // The state is plain data; a panic while holding the lock cannot leave it invalid.
        self.inner
            .state
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
    }

    /// The document as compact JSON, updated on every change.
    pub fn subscribe(&self) -> watch::Receiver<Arc<str>> {
        // Under the lock, so no change slips in between the snapshot and the subscription.
        let mut state = self.state();
        if state.unpublished {
            self.send_snapshot(&mut state);
        }
        self.inner.snapshots.subscribe()
    }

    /// The latest artwork, updated when a new image arrives or the artwork goes
    /// ([`Self::clear_artwork`]).
    pub fn artwork(&self) -> watch::Receiver<Option<Artwork>> {
        self.inner.artwork.subscribe()
    }

    /// Replaces a section; `Value::Null` removes it.
    pub fn set(&self, section: &str, value: Value) {
        let mut state = self.state();
        if value.is_null() {
            state.sections.remove(section);
        } else {
            state.sections.insert(section.to_owned(), value);
        }
        self.publish(&mut state);
    }

    /// Merges an object into a section: each key in `update` replaces the same key in the
    /// section (a `null` removes it) and other keys stay. For sections filled in one
    /// message at a time, such as the iAP2 device details (`device`).
    pub fn merge(&self, section: &str, update: Value) {
        let mut state = self.state();
        let entry = state
            .sections
            .entry(section.to_owned())
            .or_insert_with(|| Value::Object(Map::new()));
        merge_into(entry, update);
        self.publish(&mut state);
    }

    /// Removes sections, e.g. everything that belonged to a session that ended.
    pub fn clear(&self, sections: &[&str]) {
        let mut state = self.state();
        for section in sections {
            state.sections.remove(*section);
        }
        self.publish(&mut state);
    }

    /// Appends a raw event to the log.
    pub fn log(&self, source: &str, kind: &str, detail: Value) {
        let mut state = self.state();
        let time_ms = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |d| u64::try_from(d.as_millis()).unwrap_or(u64::MAX));
        if state.log.len() == LOG_LEN {
            state.log.pop_front();
        }
        let mut entry = Map::new();
        entry.insert("timeMs".to_owned(), time_ms.into());
        entry.insert("source".to_owned(), source.into());
        entry.insert("kind".to_owned(), kind.into());
        entry.insert("detail".to_owned(), detail);
        state.log.push_back(Value::Object(entry));
        self.publish(&mut state);
    }

    /// Stores new artwork and records it in the `artwork` section.
    pub fn set_artwork(&self, data: Bytes, extra: Value) {
        let content_type = sniff_image(&data);
        let mut state = self.state();
        state.artwork_version += 1;
        let version = state.artwork_version;
        let mut section = serde_json::json!({
            "version": version,
            "bytes": data.len(),
            "contentType": content_type,
        });
        merge_into(&mut section, extra);
        state.sections.insert("artwork".to_owned(), section);
        self.inner.artwork.send_replace(Some(Artwork {
            version,
            data,
            content_type,
        }));
        self.publish(&mut state);
    }

    /// Drops the artwork.
    pub fn clear_artwork(&self) {
        let mut state = self.state();
        state.sections.remove("artwork");
        self.inner.artwork.send_replace(None);
        self.publish(&mut state);
    }

    fn publish(&self, state: &mut State) {
        state.version += 1;
        if self.inner.snapshots.receiver_count() == 0 {
            state.unpublished = true;
            return;
        }
        self.send_snapshot(state);
    }

    fn send_snapshot(&self, state: &mut State) {
        state.unpublished = false;
        let snapshot = Snapshot {
            sections: &state.sections,
            version: state.version,
            log: &state.log,
        };
        // Serializing JSON values cannot fail (their keys are strings).
        if let Ok(json) = serde_json::to_string(&snapshot) {
            self.inner.snapshots.send_replace(Arc::from(json));
        }
    }
}

/// The published document: the sections and, in their sorted places among them (as a JSON
/// object orders its keys), `log` and `version`, which replace sections of those names.
/// Serialized from the state as it is, without copying it.
struct Snapshot<'a> {
    sections: &'a Map<String, Value>,
    version: u64,
    log: &'a VecDeque<Value>,
}

impl serde::Serialize for Snapshot<'_> {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        use serde::ser::SerializeMap as _;
        let mut map = serializer.serialize_map(None)?;
        let (mut log, mut version) = (false, false);
        for (key, value) in self.sections {
            if !log && key.as_str() >= "log" {
                map.serialize_entry("log", self.log)?;
                log = true;
            }
            if !version && key.as_str() >= "version" {
                map.serialize_entry("version", &self.version)?;
                version = true;
            }
            if key != "log" && key != "version" {
                map.serialize_entry(key, value)?;
            }
        }
        if !log {
            map.serialize_entry("log", self.log)?;
        }
        if !version {
            map.serialize_entry("version", &self.version)?;
        }
        map.end()
    }
}

fn merge_into(target: &mut Value, update: Value) {
    match (target, update) {
        (Value::Object(target), Value::Object(update)) => {
            for (key, value) in update {
                if value.is_null() {
                    target.remove(&key);
                } else {
                    target.insert(key, value);
                }
            }
        }
        (target, update) => *target = update,
    }
}

fn sniff_image(data: &[u8]) -> &'static str {
    if data.starts_with(&[0xFF, 0xD8, 0xFF]) {
        "image/jpeg"
    } else if data.starts_with(b"\x89PNG\r\n\x1a\n") {
        "image/png"
    } else {
        "application/octet-stream"
    }
}

/// Converts a property list dictionary to a JSON object (see [`plist_to_json`]).
pub fn dictionary_to_json(dict: &plist::Dictionary) -> Value {
    Value::Object(
        dict.iter()
            .map(|(k, v)| (k.clone(), plist_to_json(v)))
            .collect(),
    )
}

/// Converts a property list value (as the CarPlay session sends) to JSON. Data becomes
/// `{"bytes": N, "hex": ...}` with at most 64 bytes shown; dates become RFC 3339 strings.
pub fn plist_to_json(value: &plist::Value) -> Value {
    match value {
        plist::Value::Array(items) => Value::Array(items.iter().map(plist_to_json).collect()),
        plist::Value::Dictionary(dict) => dictionary_to_json(dict),
        plist::Value::Boolean(b) => Value::Bool(*b),
        plist::Value::Data(data) => {
            use std::fmt::Write as _;
            let hex = data.iter().take(64).fold(String::new(), |mut s, b| {
                let _ = write!(s, "{b:02x}");
                s
            });
            serde_json::json!({ "bytes": data.len(), "hex": hex })
        }
        plist::Value::Date(date) => Value::String(date.to_xml_format()),
        plist::Value::Real(r) => {
            serde_json::Number::from_f64(*r).map_or(Value::Null, Value::Number)
        }
        plist::Value::Integer(i) => i
            .as_signed()
            .map(Value::from)
            .or_else(|| i.as_unsigned().map(Value::from))
            .unwrap_or(Value::Null),
        plist::Value::String(s) => Value::String(s.clone()),
        plist::Value::Uid(uid) => Value::from(uid.get()),
        _ => Value::Null,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn snapshot(metadata: &Metadata) -> Value {
        serde_json::from_str(&metadata.subscribe().borrow()).unwrap()
    }

    #[test]
    fn sections_merge_and_clear() {
        let metadata = Metadata::new();
        metadata.merge(
            "nowPlaying",
            serde_json::json!({"title": "A", "artist": "B", "elapsedMs": 1}),
        );
        metadata.merge(
            "nowPlaying",
            serde_json::json!({"elapsedMs": 2, "artist": null}),
        );
        metadata.set("phone", serde_json::json!({"name": "iPhone"}));
        let doc = snapshot(&metadata);
        assert_eq!(
            doc["nowPlaying"],
            serde_json::json!({"title": "A", "elapsedMs": 2})
        );
        assert_eq!(doc["phone"]["name"], "iPhone");
        assert_eq!(doc["version"], 3);
        metadata.clear(&["nowPlaying"]);
        metadata.set("phone", Value::Null);
        let doc = snapshot(&metadata);
        assert!(doc.get("nowPlaying").is_none() && doc.get("phone").is_none());
    }

    /// The snapshot is the JSON object of the sections with `version` and `log` put in, as
    /// it was when it was built from a copy of them; sections of those names give way.
    #[test]
    fn snapshots_put_version_and_log_among_the_sections() {
        let metadata = Metadata::new();
        let _subscriber = metadata.subscribe();
        metadata.set(
            "audio",
            serde_json::json!({"1": {"type": 96, "gain": -2.5}}),
        );
        metadata.set("lanes", serde_json::json!([1, 2]));
        metadata.set("log", serde_json::json!("a section named log"));
        metadata.set("logs", serde_json::json!("after log"));
        metadata.set(
            "phone",
            serde_json::json!({"name": "Anna\u{2019}s \"iPhone\"\n"}),
        );
        metadata.set("verbose", serde_json::json!(true));
        metadata.set("version", serde_json::json!("a section named version"));
        metadata.set("video", serde_json::json!({"codec": "H264"}));
        metadata.log("session", "started", serde_json::json!("10.0.0.2:1234"));

        let state = metadata.state();
        let mut document = state.sections.clone();
        document.insert("version".to_owned(), state.version.into());
        document.insert(
            "log".to_owned(),
            Value::Array(state.log.iter().cloned().collect()),
        );
        let expected = Value::Object(document).to_string();
        drop(state);
        assert_eq!(**metadata.subscribe().borrow(), *expected);
        // Also with nothing but the log and the version.
        let empty = Metadata::new();
        empty.log("session", "started", Value::Null);
        assert_eq!(snapshot(&empty)["version"], 1);
        assert_eq!(snapshot(&empty)["log"][0]["kind"], "started");
    }

    /// With nobody subscribed, changes are not written out; the next subscriber gets the
    /// document as it is, and every change from then on.
    #[test]
    fn snapshots_wait_for_a_subscriber() {
        let parse = |json: &str| serde_json::from_str::<Value>(json).unwrap();
        let metadata = Metadata::new();
        metadata.set("phone", serde_json::json!({"name": "iPhone"}));
        metadata.set("video", serde_json::json!({"codec": "H264"}));
        assert!(metadata.state().unpublished);
        let mut snapshots = metadata.subscribe();
        let doc = parse(&snapshots.borrow_and_update());
        assert_eq!(
            (doc["version"].as_u64(), &doc["video"]["codec"]),
            (Some(2), &"H264".into())
        );
        metadata.set("video", Value::Null);
        assert!(!metadata.state().unpublished);
        assert!(snapshots.has_changed().unwrap());
        let doc = parse(&snapshots.borrow_and_update());
        assert_eq!(doc["version"], 3);
        assert!(doc.get("video").is_none());
        drop(snapshots);
        metadata.set("phone", Value::Null);
        assert!(metadata.state().unpublished);
        let doc = snapshot(&metadata);
        assert_eq!(doc["version"], 4);
        assert!(doc.get("phone").is_none());
    }

    #[test]
    fn png_artwork_is_typed() {
        let metadata = Metadata::new();
        metadata.set_artwork(
            Bytes::from_static(b"\x89PNG\r\n\x1a\nrest"),
            serde_json::json!({ "transferId": 7 }),
        );
        let art = metadata.artwork().borrow().clone().unwrap();
        assert_eq!((art.version, art.content_type), (1, "image/png"));
        assert_eq!(snapshot(&metadata)["artwork"]["contentType"], "image/png");
    }

    #[test]
    fn log_is_bounded_and_artwork_is_typed() {
        let metadata = Metadata::new();
        for i in 0..(LOG_LEN + 5) {
            metadata.log("session", "command", serde_json::json!(i));
        }
        let doc = snapshot(&metadata);
        let log = doc["log"].as_array().unwrap();
        assert_eq!(log.len(), LOG_LEN);
        assert_eq!(log[0]["detail"], 5);
        metadata.set_artwork(
            Bytes::from_static(&[0xFF, 0xD8, 0xFF, 0xE0]),
            serde_json::json!({"transferId": 7}),
        );
        let art = metadata.artwork().borrow().clone().unwrap();
        assert_eq!((art.version, art.content_type), (1, "image/jpeg"));
        assert_eq!(snapshot(&metadata)["artwork"]["transferId"], 7);
        metadata.clear_artwork();
        assert!(metadata.artwork().borrow().is_none());
        // The next phone's image gets a new version: a page that still shows
        // `/artwork?v=1` must not take it for the image it has.
        metadata.set_artwork(
            Bytes::from_static(b"\x89PNG\r\n\x1a\n"),
            serde_json::json!({}),
        );
        assert_eq!(metadata.artwork().borrow().as_ref().unwrap().version, 2);
        assert_eq!(snapshot(&metadata)["artwork"]["version"], 2);
    }

    #[test]
    fn plist_values_convert() {
        let mut dict = plist::Dictionary::new();
        dict.insert("n".into(), plist::Value::Integer((-1i64).into()));
        dict.insert("b".into(), true.into());
        dict.insert("d".into(), plist::Value::Data(vec![0xAB; 100]));
        dict.insert("s".into(), "x".into());
        let json = plist_to_json(&plist::Value::Dictionary(dict));
        assert_eq!(json["n"], -1);
        assert_eq!(json["b"], true);
        assert_eq!(json["d"]["bytes"], 100);
        assert_eq!(json["d"]["hex"].as_str().unwrap().len(), 128);
        assert_eq!(json["s"], "x");
    }
}
