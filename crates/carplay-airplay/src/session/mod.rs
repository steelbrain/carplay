//! The CarPlay session: one control connection from the iPhone, with its event channel and
//! media streams.
//!
//! The application sees a session through [`SessionEvent`]s (video, audio, mode changes,
//! requests from the phone) and drives it through a [`SessionHandle`] (touch input, UI
//! requests, microphone audio).

mod admission;
mod control;
mod events;
mod liveness;
mod streams;

use std::net::SocketAddr;

use bytes::Bytes;
use plist::Dictionary;
use tokio::sync::mpsc;

use crate::audio_format::AudioFormat;
use crate::screen::Codec;

pub(crate) use admission::{LOG_INTERVAL, Line, Sessionless};
pub(crate) use control::{SETUP_DEADLINE, run_control_connection};
pub(crate) use liveness::PHONE_SILENCE_LIMIT;

/// Identifies one session for the lifetime of the process.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct SessionId(pub u64);

/// Identifies one media stream within a session (the phone's `streamConnectionID`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct StreamId(pub u64);

/// Information the phone sends about itself in the session SETUP.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PhoneInfo {
    /// The phone's Bluetooth MAC (`deviceID`).
    pub device_id: Option<String>,
    /// Device name.
    pub name: Option<String>,
    /// Model identifier.
    pub model: Option<String>,
    /// OS version.
    pub os_version: Option<String>,
    /// AirPlay source version.
    pub source_version: Option<String>,
}

/// A downlink audio stream the phone set up.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AudioStreamInfo {
    /// Stream identifier.
    pub id: StreamId,
    /// Stream type: 100 main, 101 alternate, 102 main high (media).
    pub stream_type: i64,
    /// Audio type, e.g. `media`, `telephony`, `speechRecognition`, `default`, `alert`.
    pub audio_type: String,
    /// Wire format.
    pub format: AudioFormat,
    /// Samples per packet, when the phone states it.
    pub frames_per_packet: Option<u32>,
    /// Latency the phone asked for, in milliseconds.
    pub latency_ms: Option<u32>,
    /// Whether the phone also wants microphone audio on this stream.
    pub wants_microphone: bool,
}

/// Something that happened in a session.
#[derive(Debug, Clone)]
pub enum SessionEvent {
    /// A phone connected; use the handle to send input.
    Started {
        /// Session.
        session: SessionId,
        /// Handle for sending commands to the phone.
        handle: SessionHandle,
        /// Phone address.
        peer: SocketAddr,
    },
    /// Pair-verify against a stored pairing completed, and the control channel is encrypted.
    /// A transient pair-setup, which anyone may run with the fixed setup code, reports
    /// nothing: it stores nothing, and gives no session.
    Verified {
        /// Session.
        session: SessionId,
        /// The phone's pairing identifier: the key it is stored under in the
        /// [`PairingStore`](carplay_hap::PairingStore).
        controller: String,
    },
    /// The phone described itself (session SETUP).
    Phone {
        /// Session.
        session: SessionId,
        /// Details.
        info: PhoneInfo,
    },
    /// The screen stream's decoder configuration.
    VideoConfig {
        /// Session.
        session: SessionId,
        /// Codec.
        codec: Codec,
        /// `avcC` / `hvcC` record.
        record: Bytes,
    },
    /// A video frame: 4-byte big-endian length-prefixed NAL units.
    VideoFrame {
        /// Session.
        session: SessionId,
        /// Frame data.
        data: Bytes,
        /// Presentation timestamp (NTP 32.32, phone clock).
        timestamp: u64,
    },
    /// The screen stream ended.
    VideoStopped {
        /// Session.
        session: SessionId,
    },
    /// An audio stream was set up.
    AudioStarted {
        /// Session.
        session: SessionId,
        /// Stream details.
        stream: AudioStreamInfo,
    },
    /// An audio packet (decrypted payload; PCM is big-endian).
    Audio {
        /// Session.
        session: SessionId,
        /// Stream.
        stream: StreamId,
        /// RTP timestamp in samples.
        timestamp: u32,
        /// Payload.
        payload: Bytes,
    },
    /// An audio stream was torn down.
    AudioStopped {
        /// Session.
        session: SessionId,
        /// Stream.
        stream: StreamId,
    },
    /// The phone reported resource and app-state ownership (`modesChanged`).
    ModesChanged {
        /// Session.
        session: SessionId,
        /// The `params` dictionary as sent.
        modes: Dictionary,
    },
    /// The phone asks the head unit to drop Bluetooth to it (`disableBluetooth`).
    DisableBluetooth {
        /// Session.
        session: SessionId,
        /// The phone's Bluetooth MAC.
        device_id: String,
    },
    /// Duck main audio by `volume_db` over `duration_ms`.
    DuckAudio {
        /// Session.
        session: SessionId,
        /// Ramp duration.
        duration_ms: f64,
        /// Target attenuation in dB (negative).
        volume_db: f64,
    },
    /// Restore main audio volume.
    UnduckAudio {
        /// Session.
        session: SessionId,
        /// Ramp duration.
        duration_ms: f64,
    },
    /// The phone asks to show the head unit's native UI (`requestUI`).
    RequestUi {
        /// Session.
        session: SessionId,
        /// Optional URL naming what to show.
        url: Option<String>,
    },
    /// A `/command` from the phone that this crate does not handle itself, passed on as
    /// sent.
    PhoneCommand {
        /// Session.
        session: SessionId,
        /// The command's `type`.
        kind: String,
        /// The command's `params` (empty if it had none).
        params: Dictionary,
    },
    /// The phone opened the iAP2 tunnel (data stream type 130). An iAP2 accessory should
    /// start a fresh link on it (zero-ACK profile) and send with
    /// [`SessionHandle::send_iap2`].
    Iap2TunnelOpened {
        /// Session.
        session: SessionId,
    },
    /// The iAP2 tunnel closed.
    Iap2TunnelClosed {
        /// Session.
        session: SessionId,
    },
    /// iAP2 link-layer bytes from the phone, from the tunnel stream or `iAPSendMessage`.
    Iap2Data {
        /// Session.
        session: SessionId,
        /// Raw iAP2 link-layer bytes.
        data: Bytes,
    },
    /// The session ended.
    Ended {
        /// Session.
        session: SessionId,
        /// Why.
        reason: String,
    },
}

/// Siri button actions for [`SessionHandle::request_siri`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum SiriAction {
    /// Prepare Siri (e.g. on button down before a long press).
    Prewarm = 1,
    /// Button pressed.
    ButtonDown = 2,
    /// Button released.
    ButtonUp = 3,
}

#[derive(Debug)]
pub(crate) enum SessionCommand {
    HidReport {
        device_uuid: String,
        report: Vec<u8>,
    },
    RequestUi {
        url: Option<String>,
    },
    ForceKeyFrame,
    RequestSiri(SiriAction),
    SetNightMode(bool),
    ChangeModes(Dictionary),
    Iap2Data(Bytes),
    Microphone {
        stream: StreamId,
        payload: Bytes,
        frames: u32,
    },
    MicrophoneGap {
        stream: StreamId,
        frames: u32,
    },
    Close,
}

/// Sends commands to the phone in a running session. Cheap to clone. Dropping every handle
/// leaves the session running (use [`SessionHandle::close`] to end it); commands sent after the
/// session ended are dropped.
#[derive(Debug, Clone)]
pub struct SessionHandle {
    id: SessionId,
    commands: mpsc::UnboundedSender<SessionCommand>,
}

impl SessionHandle {
    pub(crate) fn new(id: SessionId, commands: mpsc::UnboundedSender<SessionCommand>) -> Self {
        Self { id, commands }
    }

    /// The session this handle drives.
    pub fn id(&self) -> SessionId {
        self.id
    }

    fn send(&self, command: SessionCommand) {
        // A closed channel means the session ended; dropping the command is correct.
        let _ = self.commands.send(command);
    }

    /// Sends a HID input report for the device with `device_uuid` (see [`crate::hid::uuid`]).
    pub fn send_hid_report(&self, device_uuid: &str, report: &[u8]) {
        self.send(SessionCommand::HidReport {
            device_uuid: device_uuid.to_owned(),
            report: report.to_vec(),
        });
    }

    /// Asks the phone to bring CarPlay to the foreground.
    pub fn request_ui(&self, url: Option<String>) {
        self.send(SessionCommand::RequestUi { url });
    }

    /// Asks the phone for a key frame.
    pub fn force_key_frame(&self) {
        self.send(SessionCommand::ForceKeyFrame);
    }

    /// Sends a Siri button action.
    pub fn request_siri(&self, action: SiriAction) {
        self.send(SessionCommand::RequestSiri(action));
    }

    /// Switches the phone's UI between day and night appearance.
    pub fn set_night_mode(&self, night: bool) {
        self.send(SessionCommand::SetNightMode(night));
    }

    /// Requests a change of resource ownership (`changeModes`).
    pub fn change_modes(&self, params: Dictionary) {
        self.send(SessionCommand::ChangeModes(params));
    }

    /// Sends iAP2 link-layer bytes to the phone as an `iAPSendMessage` command (after RECORD).
    /// The phone answers on the tunnel stream, as [`SessionEvent::Iap2Data`].
    pub fn send_iap2(&self, data: Bytes) {
        self.send(SessionCommand::Iap2Data(data));
    }

    /// Sends microphone audio on `stream` in the stream's format: 16-bit big-endian PCM or
    /// one Opus packet. `frames` is the samples per channel it holds, at the stream's own rate
    /// (the RTP timestamp step: 480 for 20 ms of 24 kHz Opus).
    pub fn send_microphone(&self, stream: StreamId, payload: Bytes, frames: u32) {
        self.send(SessionCommand::Microphone {
            stream,
            payload,
            frames,
        });
    }

    /// Notes microphone audio that will not be sent (a dropped capture chunk or a frame that
    /// failed to encode): the next packet's RTP timestamp moves on by `frames`, so the phone
    /// sees the gap instead of audio running early.
    pub fn skip_microphone(&self, stream: StreamId, frames: u32) {
        self.send(SessionCommand::MicrophoneGap { stream, frames });
    }

    /// Ends the session.
    pub fn close(&self) {
        self.send(SessionCommand::Close);
    }
}
