//! What the receiver asks of the app. The JNI layer turns each [`Output`] into a call on the
//! app's callback object; tests collect them.

use std::sync::Arc;

use bytes::Bytes;
use serde::Serialize;

use crate::audio::{AudioOpen, MicCodec};
use crate::video::DecoderConfig;

/// Something for the app to do or show.
#[derive(Debug, Clone)]
pub enum Output {
    /// A control event, passed to the app as JSON.
    Event(Event),
    /// A log line.
    Log {
        /// `android.util.Log` priority (2 verbose ... 6 error).
        priority: i32,
        /// Text.
        message: String,
    },
    /// Configure the video decoder.
    VideoConfig {
        /// Codec and parameter sets.
        config: DecoderConfig,
        /// The CarPlay screen size.
        width: u16,
        /// See `width`.
        height: u16,
    },
    /// An Annex-B access unit.
    VideoFrame {
        /// Data.
        data: Bytes,
        /// Presentation time in microseconds (phone clock).
        pts_us: i64,
    },
    /// Open an audio stream.
    AudioOpen(AudioOpen),
    /// A packet for an open stream (PCM already little-endian).
    Audio {
        /// Stream ID.
        stream: u64,
        /// Packet.
        data: Bytes,
        /// Its RTP timestamp, in ticks of the stream's clock (for the playout).
        timestamp: u32,
    },
    /// Bytes to write to a Bluetooth RFCOMM connection.
    BluetoothWrite {
        /// Connection ID the app assigned.
        conn: u64,
        /// Data.
        data: Bytes,
    },
    /// Album artwork for what is playing (JPEG or PNG as the phone sent it), or `None` when
    /// it went away.
    Artwork(Option<Bytes>),
}

/// Control events (the `type` field of the JSON tells them apart).
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(tag = "type", rename_all = "camelCase")]
pub enum Event {
    /// Where the connection stands.
    #[serde(rename_all = "camelCase")]
    Status {
        /// `waiting`, `bluetooth` (iAP2 running), `joining` (the phone was sent to Wi-Fi),
        /// or `connected`.
        phase: &'static str,
        /// The phone's name, once known.
        phone: Option<String>,
        /// The phone's Bluetooth address, once known.
        address: Option<String>,
        /// `bluetooth` and `joining`: the phone was not a known one when its connection
        /// opened, so it has just paired (the home screen's pairing guide shows its last
        /// step); `false` for a known phone reconnecting, and in the other phases.
        new_phone: bool,
    },
    /// The paired and known phones changed (see `Native.knownPhones`).
    Phones,
    /// The metadata document (see [`carplay_metadata::metadata`]).
    Metadata {
        /// JSON text.
        #[serde(serialize_with = "text")]
        json: Arc<str>,
    },
    /// Advertise the AirPlay service with Bonjour.
    #[serde(rename_all = "camelCase")]
    Advertise {
        /// Instance name.
        name: String,
        /// Control port.
        port: u16,
        /// TXT record.
        txt: Vec<(String, String)>,
    },
    /// Try to reach these iPhones over Bluetooth (most recent first); the app may add
    /// bonded phones.
    DialPhones {
        /// Bluetooth addresses.
        addresses: Vec<String>,
    },
    /// An iPhone connected over Bluetooth accepted the receiver's iAP2 identification (ends
    /// the app's pairing window once the phone is bonded).
    PhoneIdentified {
        /// The phone's Bluetooth address.
        address: String,
    },
    /// Close a Bluetooth connection.
    BluetoothClose {
        /// Connection ID.
        #[serde(serialize_with = "id")]
        conn: u64,
    },
    /// The phone asked to drop Bluetooth (it moved everything to Wi-Fi).
    DisableBluetooth {
        /// The phone's Bluetooth address.
        address: String,
    },
    /// The host screen opened (the user tapped the host app in the CarPlay dock: show
    /// Android; or held Back on a remote: show the receiver's own screen) or closed (CarPlay
    /// is back).
    #[serde(rename_all = "camelCase")]
    HostScreen {
        /// Open or closed.
        open: bool,
        /// Closed because the phone took the screen back (a call, Siri), not by the user.
        by_phone: bool,
        /// Opened by holding Back: show the receiver's own screen rather than Android's
        /// launcher.
        receiver: bool,
    },
    /// On a shared network: the iPhone was asked to start CarPlay but never connected, or
    /// no network can be handed over (`message`); or that is over (`None`): it has connected
    /// since, or the last Bluetooth link left without a network ended (the next one asks the
    /// phone again).
    #[serde(rename_all = "camelCase")]
    NetworkProblem {
        /// The technical reason (English, for the app's Details).
        message: Option<String>,
        /// The iPhone was sent to the network and did not connect over it: the app forgets
        /// an answer the iPhone gave (0x5701), so the next start asks again.
        no_connection: bool,
    },
    /// Shared-network mode: the iPhone was asked for its Wi-Fi network (`asked`; iOS asks
    /// its user), and what came of it (`answered`, `declined`, `unavailable`, `timedOut`).
    #[serde(rename_all = "camelCase")]
    PhoneWifi {
        /// See above.
        outcome: &'static str,
        /// The SSID it named.
        ssid: Option<String>,
        /// Why that network is not used, if it is not.
        problem: Option<String>,
    },
    /// Shared-network mode: the network handed to the iPhone. `ssidFrom` and
    /// `passphraseFrom`: `host`, `settings`, `unknown` (no password) or `device` (the
    /// iPhone's answer). What the app should keep so the next start does not ask the
    /// iPhone again: `rememberSsid`, `rememberPassphrase`.
    #[serde(rename_all = "camelCase")]
    SharedNetwork {
        /// SSID.
        ssid: String,
        /// Where it came from.
        ssid_from: &'static str,
        /// Where the passphrase came from.
        passphrase_from: &'static str,
        /// The name to keep.
        remember_ssid: Option<String>,
        /// The password to keep.
        remember_passphrase: Option<String>,
    },
    /// The video stream ended.
    VideoStop,
    /// Close an audio stream; `None` closes all.
    AudioClose {
        /// Stream ID.
        #[serde(serialize_with = "optional_id")]
        stream: Option<u64>,
    },
    /// Change the volume of duckable streams.
    #[serde(rename_all = "camelCase")]
    Duck {
        /// Linear gain, 0 to 1.
        gain: f32,
        /// Ramp duration.
        ramp_ms: u32,
    },
    /// Start capturing the microphone for a stream, in 20 ms packets passed back through
    /// `Native.microphone`: 16-bit little-endian PCM, or one Opus packet each (`codec`).
    #[serde(rename_all = "camelCase")]
    MicOpen {
        /// Stream ID.
        #[serde(serialize_with = "id")]
        stream: u64,
        /// `pcm` or `opus`.
        codec: MicCodec,
        /// Capture rate, and the Opus encoder's rate.
        sample_rate: u32,
        /// Channel count.
        channels: u8,
        /// Frames in one 20 ms packet (320, 480 or 960 for Opus).
        frames_per_packet: u32,
        /// Opus bit rate in bit/s; 0 for PCM.
        bitrate: u32,
        /// CarPlay audio type (`telephony`, `speechRecognition`, ...).
        audio_type: String,
    },
    /// Stop capturing for a stream.
    MicClose {
        /// Stream ID.
        #[serde(serialize_with = "id")]
        stream: u64,
    },
    /// The receiver stopped by itself (a fatal error).
    Stopped {
        /// Why.
        reason: String,
    },
}

fn text<S: serde::Serializer>(value: &Arc<str>, serializer: S) -> Result<S::Ok, S::Error> {
    serializer.serialize_str(value)
}

/// A stream or connection ID as the app's `long`: the same bits the JNI calls pass it
/// (`onAudioOpen`, `onBluetoothWrite`) and it passes back (`Native.microphone`). The phone
/// picks stream IDs from all 64 bits, and Android's `org.json` cannot read a number past
/// `Long.MAX_VALUE` as a `long` (`getLong` gives `Long.MAX_VALUE`).
#[allow(clippy::trivially_copy_pass_by_ref)] // The signature `serialize_with` calls.
fn id<S: serde::Serializer>(value: &u64, serializer: S) -> Result<S::Ok, S::Error> {
    serializer.serialize_i64(value.cast_signed())
}

/// [`id`], or `null`.
#[allow(clippy::ref_option)] // The signature `serialize_with` calls.
fn optional_id<S: serde::Serializer>(
    value: &Option<u64>,
    serializer: S,
) -> Result<S::Ok, S::Error> {
    match value {
        Some(value) => id(value, serializer),
        None => serializer.serialize_none(),
    }
}

impl Event {
    /// The event as JSON text.
    pub fn to_json(&self) -> String {
        serde_json::to_string(self).unwrap_or_else(|_| "{\"type\":\"invalid\"}".to_owned())
    }
}

/// Where outputs go. Implementations must not block for long: the receiver calls it from
/// its event loop.
pub trait Sink: Send + Sync + 'static {
    /// Delivers an output. Returns `false` if it was dropped (a full video queue), so the
    /// receiver can ask the phone for a key frame.
    fn send(&self, output: Output) -> bool;
}

impl<F> Sink for F
where
    F: Fn(Output) -> bool + Send + Sync + 'static,
{
    fn send(&self, output: Output) -> bool {
        self(output)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn events_serialize_with_a_type_tag() {
        let status = Event::Status {
            phase: "connected",
            phone: Some("iPhone".into()),
            address: Some("AA:BB:CC:DD:EE:01".into()),
            new_phone: false,
        };
        assert_eq!(
            status.to_json(),
            r#"{"type":"status","phase":"connected","phone":"iPhone","address":"AA:BB:CC:DD:EE:01","newPhone":false}"#
        );
        assert_eq!(Event::Phones.to_json(), r#"{"type":"phones"}"#);
        let mic = Event::MicOpen {
            stream: 3,
            codec: MicCodec::Opus,
            sample_rate: 24_000,
            channels: 1,
            frames_per_packet: 480,
            bitrate: 32_000,
            audio_type: "speechRecognition".into(),
        };
        assert_eq!(
            mic.to_json(),
            r#"{"type":"micOpen","stream":3,"codec":"opus","sampleRate":24000,"channels":1,"framesPerPacket":480,"bitrate":32000,"audioType":"speechRecognition"}"#
        );
        let advertise = Event::Advertise {
            name: "Car".into(),
            port: 7000,
            txt: vec![("pi".into(), "x".into())],
        };
        assert_eq!(
            advertise.to_json(),
            r#"{"type":"advertise","name":"Car","port":7000,"txt":[["pi","x"]]}"#
        );
        assert_eq!(Event::VideoStop.to_json(), r#"{"type":"videoStop"}"#);
        let host = Event::HostScreen {
            open: false,
            by_phone: true,
            receiver: false,
        };
        assert_eq!(
            host.to_json(),
            r#"{"type":"hostScreen","open":false,"byPhone":true,"receiver":false}"#
        );
        let chosen = Event::SharedNetwork {
            ssid: "Home".into(),
            ssid_from: "device",
            passphrase_from: "device",
            remember_ssid: None,
            remember_passphrase: Some("phone password".into()),
        };
        assert_eq!(
            chosen.to_json(),
            r#"{"type":"sharedNetwork","ssid":"Home","ssidFrom":"device","passphraseFrom":"device","rememberSsid":null,"rememberPassphrase":"phone password"}"#
        );
        let asked = Event::PhoneWifi {
            outcome: "declined",
            ssid: None,
            problem: None,
        };
        assert_eq!(
            asked.to_json(),
            r#"{"type":"phoneWifi","outcome":"declined","ssid":null,"problem":null}"#
        );
    }

    /// The phone picks stream IDs from all 64 bits (it sends them as signed plist integers),
    /// and the app holds each as the `long` the JNI calls pass it (`onAudioOpen`). Android's
    /// `org.json` reads a number past `Long.MAX_VALUE` as a double, which `getLong` turns into
    /// `Long.MAX_VALUE`, so the events carry those same bits.
    #[test]
    fn ids_carry_the_bits_of_the_apps_long() {
        let big = u64::MAX - 4;
        assert_eq!(big.cast_signed(), -5);
        assert_eq!(
            Event::AudioClose { stream: Some(big) }.to_json(),
            r#"{"type":"audioClose","stream":-5}"#
        );
        assert_eq!(
            Event::AudioClose { stream: None }.to_json(),
            r#"{"type":"audioClose","stream":null}"#
        );
        assert_eq!(
            Event::MicClose { stream: big }.to_json(),
            r#"{"type":"micClose","stream":-5}"#
        );
        let mic = Event::MicOpen {
            stream: big,
            codec: MicCodec::Pcm,
            sample_rate: 16_000,
            channels: 1,
            frames_per_packet: 320,
            bitrate: 0,
            audio_type: "telephony".into(),
        };
        assert!(
            mic.to_json().contains(r#""stream":-5,"#),
            "{}",
            mic.to_json()
        );
        assert_eq!(
            Event::BluetoothClose { conn: big }.to_json(),
            r#"{"type":"bluetoothClose","conn":-5}"#
        );
        // IDs below 2^63 read the same as before.
        assert_eq!(
            Event::MicClose { stream: 7 }.to_json(),
            r#"{"type":"micClose","stream":7}"#
        );
    }
}
