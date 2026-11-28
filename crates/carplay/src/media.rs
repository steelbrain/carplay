//! Routes a session's video and audio to the screen and speakers, the microphone to the
//! phone, and touches and keys from the window back to the phone as HID reports (the arrow
//! keys, Enter and Escape through [`KnobMapper`] as CarPlay's knob). Also keeps the home
//! screen's model and sends it to the window when it changes.

use std::collections::HashMap;
use std::sync::mpsc as std_mpsc;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use bytes::Bytes;
use carplay_airplay::audio_format::{AudioCodec as WireCodec, AudioFormat as WireFormat};
use carplay_airplay::hid::{self, KnobState, MediaButton, Touch};
use carplay_airplay::info::stream_type;
use carplay_airplay::knob::{KnobKey, KnobLayout, KnobMapper, KnobOutput};
use carplay_airplay::playback::{Heard, PlaybackClock};
use carplay_airplay::screen::Codec;
use carplay_airplay::session::{
    AudioStreamInfo, SessionEvent, SessionHandle, SessionId, SiriAction, StreamId,
};
use carplay_media::{
    AudioCodec, AudioFormat, CaptureChunk, Key, NavKey, PlayoutRange, TouchEvent, UiCommand,
    UiEvent, VideoCodec,
};
use carplay_ui::{Connection, HomeModel};
use tracing::{debug, info, warn};

/// Media routing for whichever session is current.
#[derive(Debug)]
pub struct Media {
    ui: Option<std_mpsc::Sender<UiCommand>>,
    /// `CARPLAY_VIDEO_DUMP` (developers).
    dump: crate::video_dump::VideoDump,
    audio: Option<AudioWorker>,
    microphone: bool,
    /// Open microphones: the capture device and the task forwarding its chunks.
    mics: HashMap<StreamId, Microphone>,
    /// The session on screen (see [`Media::on_session_event`]).
    session: Option<(SessionId, SessionHandle)>,
    /// The session on screen set up CarPlay (session SETUP, [`SessionEvent::Phone`]).
    set_up: bool,
    /// The other open connections; one takes the screen when it sets up CarPlay.
    others: HashMap<SessionId, SessionHandle>,
    fingers: [Touch; hid::MAX_FINGERS],
    /// The knob played from the keyboard.
    knob: KnobMapper,
    /// The home screen's model as the app describes it; `in_front` is filled in here.
    home: HomeModel,
    /// The model last sent to the window.
    sent: Option<HomeModel>,
    /// The home screen is open over a running session (the user tapped the host app icon).
    host_screen: bool,
}

impl Media {
    /// `ui` is `None` when running headless; `playback` and `microphone` follow the
    /// configuration.
    pub fn new(ui: Option<std_mpsc::Sender<UiCommand>>, playback: bool, microphone: bool) -> Self {
        Self {
            ui,
            dump: crate::video_dump::VideoDump::from_env(),
            audio: playback.then(AudioWorker::spawn),
            microphone,
            mics: HashMap::new(),
            session: None,
            set_up: false,
            others: HashMap::new(),
            fingers: [Touch::default(); hid::MAX_FINGERS],
            knob: KnobMapper::new(KnobLayout::Rotate),
            home: HomeModel::default(),
            sent: None,
            host_screen: false,
        }
    }

    /// Whether the home screen is open over a running session.
    pub fn host_screen_open(&self) -> bool {
        self.host_screen
    }

    /// Shows the receiver's home screen in place of CarPlay ("Back to CarPlay",
    /// "Disconnect") and takes the main screen from the phone. Does nothing without a
    /// session.
    pub fn open_host_screen(&mut self) {
        let Some((_, handle)) = &self.session else {
            return;
        };
        // Nothing stays pressed on the phone while the home screen is up.
        for output in self.knob.release_all() {
            if let KnobOutput::Report(state) = output {
                handle.send_hid_report(hid::uuid::KNOB, &hid::knob_report(state));
            }
        }
        // The window's own release of a held finger comes once the home screen is up, when
        // touches no longer reach the phone.
        if self.fingers.iter().any(|finger| finger.down) {
            for finger in &mut self.fingers {
                finger.down = false;
            }
            handle.send_hid_report(
                hid::uuid::TOUCHSCREEN,
                &hid::touchscreen_report(&self.fingers),
            );
        }
        handle.change_modes(carplay_airplay::info::take_screen_modes());
        self.host_screen = true;
        self.fingers = [Touch::default(); hid::MAX_FINGERS];
        self.ui(UiCommand::ClearVideo);
        self.publish();
    }

    /// Closes the home screen and gives the main screen back to the phone.
    pub fn close_host_screen(&mut self) {
        if !std::mem::take(&mut self.host_screen) {
            return;
        }
        self.publish();
        if let Some((_, handle)) = &self.session {
            handle.change_modes(carplay_airplay::info::untake_screen_modes());
            handle.request_ui(None);
            handle.force_key_frame();
        }
    }

    /// The phone took the screen back by itself (for example for a call): forget the host
    /// screen without asking the phone for anything.
    pub fn host_screen_taken_by_phone(&mut self) {
        if std::mem::take(&mut self.host_screen) {
            self.publish();
        }
    }

    /// The home screen's model.
    pub fn home(&self) -> &HomeModel {
        &self.home
    }

    /// Whether the window is still open, as far as sending to it shows.
    pub fn has_window(&self) -> bool {
        self.ui.is_some()
    }

    /// Changes the home screen's model; the window gets it if it changed.
    pub fn update_home(&mut self, change: impl FnOnce(&mut HomeModel)) {
        change(&mut self.home);
        self.publish();
    }

    /// Where the audio thread records what each stream is playing, for the phone's
    /// `POST /feedback` (a new receiver brings a new one).
    pub fn set_playback_clock(&self, clock: Arc<PlaybackClock>) {
        if let Some(audio) = &self.audio {
            audio.send(AudioCommand::Clock(clock));
        }
    }

    /// Sets what the home screen says the receiver is doing.
    pub fn set_connection(&mut self, connection: Connection) {
        self.update_home(|home| home.connection = connection);
    }

    /// The CarPlay screen size changed.
    pub fn set_screen_size(&mut self, width: u16, height: u16) {
        self.ui(UiCommand::ScreenSize {
            width: u32::from(width),
            height: u32::from(height),
        });
    }

    fn publish(&mut self) {
        let mut model = self.home.clone();
        if let Connection::CarPlay { in_front, .. } = &mut model.connection {
            *in_front = !self.host_screen;
        }
        if self.sent.as_ref() != Some(&model) {
            self.sent = Some(model.clone());
            self.ui(UiCommand::Home(Box::new(model)));
        }
    }

    fn ui(&mut self, command: UiCommand) {
        if let Some(ui) = &self.ui
            && ui.send(command).is_err()
        {
            // The window is gone (closed by the user); keep running without it.
            self.ui = None;
        }
    }

    fn is_current(&self, session: SessionId) -> bool {
        self.session.as_ref().is_some_and(|(id, _)| *id == session)
    }

    /// The session on screen.
    pub fn session_id(&self) -> Option<SessionId> {
        self.session.as_ref().map(|(id, _)| *id)
    }

    /// Handles a session event; events of sessions other than the one on screen are
    /// ignored. A new connection takes the screen unless the session on screen has set up
    /// CarPlay: the receiver lets one session at a time do that (it refuses another's
    /// SETUP), so that one keeps the screen until it ends, and a connection that opens
    /// meanwhile (another phone, a port scan) takes it only once it sets up CarPlay itself.
    pub fn on_session_event(&mut self, event: &SessionEvent) {
        match event {
            SessionEvent::VideoConfig {
                session,
                codec,
                record,
            } if self.is_current(*session) => self.dump.config(*codec, record),
            SessionEvent::VideoFrame { session, data, .. } if self.is_current(*session) => {
                self.dump.frame(data);
            }
            _ => {}
        }
        match event {
            SessionEvent::Started {
                session, handle, ..
            } => {
                if self.session.is_some() && self.set_up {
                    self.others.insert(*session, handle.clone());
                } else {
                    self.show(*session, handle.clone());
                }
            }
            SessionEvent::Phone { session, .. } => {
                if let Some(handle) = self.others.remove(session) {
                    self.show(*session, handle);
                }
                if self.is_current(*session) {
                    self.set_up = true;
                }
            }
            SessionEvent::VideoConfig {
                session,
                codec,
                record,
            } if self.is_current(*session) => {
                self.ui(UiCommand::VideoConfig {
                    codec: video_codec(*codec),
                    config: record.clone(),
                });
            }
            SessionEvent::VideoFrame { session, data, .. }
                if self.is_current(*session) && !self.host_screen =>
            {
                self.ui(UiCommand::VideoFrame { data: data.clone() });
            }
            SessionEvent::VideoStopped { session } if self.is_current(*session) => {
                self.ui(UiCommand::EndVideo {
                    keep_last_frame: false,
                });
            }
            SessionEvent::AudioStarted { session, stream } if self.is_current(*session) => {
                self.start_audio(stream);
            }
            SessionEvent::Audio {
                session,
                stream,
                timestamp,
                payload,
            } if self.is_current(*session) => {
                if let Some(audio) = &self.audio {
                    audio.send(AudioCommand::Packet {
                        stream: *stream,
                        timestamp: *timestamp,
                        payload: payload.clone(),
                    });
                }
            }
            SessionEvent::AudioStopped { session, stream } if self.is_current(*session) => {
                if let Some(audio) = &self.audio {
                    audio.send(AudioCommand::Close { stream: *stream });
                }
                self.mics.remove(stream);
            }
            SessionEvent::DuckAudio {
                session,
                duration_ms,
                volume_db,
            } if self.is_current(*session) => {
                if let Some(audio) = &self.audio {
                    audio.send(AudioCommand::Duck {
                        gain: carplay_media::db_to_gain(clamp_f32(*volume_db)),
                        ramp: ramp(*duration_ms),
                    });
                }
            }
            SessionEvent::UnduckAudio {
                session,
                duration_ms,
            } if self.is_current(*session) => {
                if let Some(audio) = &self.audio {
                    audio.send(AudioCommand::Duck {
                        gain: 1.0,
                        ramp: ramp(*duration_ms),
                    });
                }
            }
            SessionEvent::Ended { session, .. } if self.is_current(*session) => self.end_current(),
            SessionEvent::Ended { session, .. } => {
                self.others.remove(session);
            }
            _ => {}
        }
    }

    /// The CarPlay server stopped, and its sessions with it, without reporting their end:
    /// forgets them as if they had ended. Returns the one that was on screen.
    pub fn end_sessions(&mut self) -> Option<SessionId> {
        self.others.clear();
        let shown = self.session_id();
        if shown.is_some() {
            self.end_current();
        }
        shown
    }

    fn end_current(&mut self) {
        self.host_screen = false;
        self.stop_everything();
        self.knob = KnobMapper::new(self.knob.layout());
        self.session = None;
        self.set_up = false;
        self.publish();
    }

    /// Puts `session` on screen in place of the current one, which stays open.
    fn show(&mut self, session: SessionId, handle: SessionHandle) {
        if let Some((previous, previous_handle)) = self.session.take() {
            self.stop_everything();
            self.others.insert(previous, previous_handle);
        }
        self.host_screen = false;
        self.knob = KnobMapper::new(self.knob.layout());
        self.session = Some((session, handle));
        self.set_up = false;
    }

    fn stop_everything(&mut self) {
        self.mics.clear();
        if let Some(audio) = &self.audio {
            audio.send(AudioCommand::CloseAll);
        }
        self.fingers = [Touch::default(); hid::MAX_FINGERS];
        self.ui(UiCommand::EndVideo {
            keep_last_frame: false,
        });
    }

    fn start_audio(&mut self, stream: &AudioStreamInfo) {
        let Some(format) = playback_format(stream) else {
            warn!(
                ?stream.format,
                audio_type = stream.audio_type,
                "unsupported audio format; the stream will be silent"
            );
            return;
        };
        let playout = playout_range(stream);
        info!(
            stream = stream.id.0,
            audio_type = stream.audio_type,
            ?format,
            ?playout,
            phone_latency_ms = stream.latency_ms,
            microphone = stream.wants_microphone,
            "audio stream"
        );
        if let Some(audio) = &self.audio {
            audio.send(AudioCommand::Open {
                stream: stream.id,
                format,
                duckable: stream.stream_type != stream_type::ALT_AUDIO,
                playout,
            });
        }
        if stream.wants_microphone && self.microphone {
            self.start_microphone(stream);
        }
    }

    fn start_microphone(&mut self, stream: &AudioStreamInfo) {
        let Some((_, handle)) = &self.session else {
            return;
        };
        let rate = stream.format.sample_rate;
        let channels = stream.format.channels;
        // Over Wi-Fi the phone picks Opus for calls and Siri, the same format both ways.
        let mut encoder = match stream.format.codec {
            WireCodec::Pcm if stream.format.bits_per_sample == 16 => None,
            WireCodec::Opus => match carplay_media::OpusEncoder::new(rate, channels) {
                Ok(encoder) => Some(encoder),
                Err(err) => {
                    warn!(%err, ?stream.format, "cannot encode the microphone; not capturing");
                    return;
                }
            },
            _ => {
                warn!(
                    ?stream.format,
                    "microphone format not supported (16-bit PCM or Opus); not capturing"
                );
                return;
            }
        };
        // 20 ms chunks; 10 ms for PCM when 20 ms is over 1200 bytes, since fragmented
        // microphone packets were dropped in field tests. 10 ms of mono PCM fits (960 bytes
        // at 48 kHz), and the receiver only offers mono microphone formats; 10 ms of 48 kHz
        // stereo (1920 bytes) would still fragment.
        let frames = if encoder.is_none() && rate * u32::from(channels) * 2 / 50 > 1200 {
            rate / 100
        } else {
            rate / 50
        };
        let (input, chunks) = match carplay_media::AudioInput::open(rate, channels, frames) {
            Ok(opened) => opened,
            Err(err) => {
                warn!(%err, "cannot open the microphone");
                return;
            }
        };
        info!(
            stream = stream.id.0,
            codec = ?stream.format.codec,
            rate,
            frames,
            "microphone capture started"
        );
        let handle = handle.clone();
        let id = stream.id;
        let device = Arc::new(Mutex::new(input));
        // Weak, so that dropping the `Microphone` closes the device at once.
        let wanted = Arc::downgrade(&device);
        let reopen = move || {
            let device = wanted.upgrade()?;
            match carplay_media::AudioInput::open(rate, channels, frames) {
                Ok((input, chunks)) => {
                    *device.lock().unwrap_or_else(PoisonError::into_inner) = input;
                    Some(chunks)
                }
                Err(err) => {
                    warn!(%err, stream = id.0, "cannot open the microphone again; the phone hears nothing");
                    None
                }
            }
        };
        let send = move |chunk: CaptureChunk| {
            // RTP timestamps count samples at the stream's own rate, Opus included. Audio
            // that is not sent still moves the timestamp on, so the phone sees the gap.
            if chunk.dropped_before > 0 {
                handle.skip_microphone(id, frames.saturating_mul(chunk.dropped_before));
            }
            let samples = &chunk.samples;
            let frames_in_chunk =
                u32::try_from(samples.len() / usize::from(channels.max(1))).unwrap_or(frames);
            let payload = if let Some(encoder) = encoder.as_mut() {
                match encoder.encode(samples) {
                    Ok(packet) => Bytes::copy_from_slice(packet),
                    Err(err) => {
                        debug!(%err, "microphone frame not encoded");
                        handle.skip_microphone(id, frames_in_chunk);
                        return;
                    }
                }
            } else {
                let mut pcm_be = Vec::with_capacity(samples.len() * 2);
                for sample in samples {
                    pcm_be.extend_from_slice(&sample.to_be_bytes());
                }
                Bytes::from(pcm_be)
            };
            handle.send_microphone(id, payload, frames_in_chunk);
        };
        let task = tokio::spawn(forward_capture(id.0, chunks, reopen, send));
        self.mics.insert(
            id,
            Microphone {
                _device: device,
                task,
            },
        );
    }

    /// Handles input for CarPlay: from the window while CarPlay is on screen, and from the
    /// preview page. Home screen actions are the app's.
    pub fn on_ui_event(&mut self, event: &UiEvent) {
        if let UiEvent::Nav { key, down } = *event {
            self.on_nav(key, down);
            return;
        }
        if self.host_screen {
            // The preview page shows no home screen: any tap there, or Home / Back, returns
            // to CarPlay.
            if matches!(
                event,
                UiEvent::Touch(TouchEvent { down: true, .. }) | UiEvent::Key(Key::Home | Key::Back)
            ) {
                self.close_host_screen();
            }
            return;
        }
        let Some((_, handle)) = &self.session else {
            return;
        };
        match event {
            UiEvent::Touch(touch) => {
                if let Some(report) = touch_report(&mut self.fingers, *touch) {
                    handle.send_hid_report(hid::uuid::TOUCHSCREEN, &report);
                }
            }
            UiEvent::Key(key) => send_key(handle, *key),
            _ => {}
        }
    }

    /// When [`on_knob_timeout`](Self::on_knob_timeout) has something to do: a tilt to
    /// centre, a held key to repeat, or Back held long enough to open the home screen.
    pub fn knob_deadline(&self) -> Option<Instant> {
        self.knob.poll_timeout()
    }

    /// Runs the knob's timers.
    pub fn on_knob_timeout(&mut self) {
        let outputs = self.knob.handle_timeout(Instant::now());
        self.apply_knob(outputs);
    }

    /// A knob key from the window. Presses count only while CarPlay is on screen; releases
    /// always, so nothing stays held.
    fn on_nav(&mut self, key: NavKey, down: bool) {
        let Some(key) = knob_key(key) else {
            return;
        };
        let now = Instant::now();
        let outputs = if down {
            if self.host_screen || self.session.is_none() {
                return;
            }
            debug!(?key, "knob key");
            self.knob.key_down(key, now)
        } else {
            self.knob.key_up(key, now)
        };
        self.apply_knob(outputs);
    }

    fn apply_knob(&mut self, outputs: Vec<KnobOutput>) {
        for output in outputs {
            match output {
                KnobOutput::Report(state) => {
                    if let Some((_, handle)) = &self.session {
                        handle.send_hid_report(hid::uuid::KNOB, &hid::knob_report(state));
                    }
                }
                KnobOutput::HostScreen => {
                    if !self.host_screen && self.session.is_some() {
                        info!("Back held: opening the home screen");
                        self.open_host_screen();
                    }
                }
            }
        }
    }
}

/// A capture device and the task sending its audio; dropping it stops both.
#[derive(Debug)]
struct Microphone {
    /// The task puts a device opened again here.
    _device: Arc<Mutex<carplay_media::AudioInput>>,
    task: tokio::task::JoinHandle<()>,
}

impl Drop for Microphone {
    fn drop(&mut self) {
        self.task.abort();
    }
}

/// The wait before a microphone whose capture ended soon after it was opened again is
/// opened once more; it doubles each time, up to [`REOPEN_WAIT_MAX`].
const REOPEN_WAIT: Duration = Duration::from_millis(500);
const REOPEN_WAIT_MAX: Duration = Duration::from_secs(4);
/// A microphone open this long since it was last opened again counts as working: the next
/// time its capture ends, it is opened again at once.
const CAPTURE_LASTED: Duration = Duration::from_secs(10);

/// Hands each captured chunk of microphone stream `stream` to `send` until capture ends. A
/// capture channel closes while its device is held when SDL shuts down under it (as when
/// the window fails and the receiver runs on headless) or loses the device (unplugged, or
/// the sound server went away): `reopen` then opens a device again and returns its chunks,
/// or `None` to stop. The first time at once; if that capture ends within
/// [`CAPTURE_LASTED`] too (a device lost again as soon as it opens), after
/// [`REOPEN_WAIT`], doubling up to [`REOPEN_WAIT_MAX`], and at once again after a capture
/// that lasted. Cancel-safe: aborting the task stops it, also while it waits.
async fn forward_capture(
    stream: u64,
    mut chunks: tokio::sync::mpsc::Receiver<CaptureChunk>,
    mut reopen: impl FnMut() -> Option<tokio::sync::mpsc::Receiver<CaptureChunk>>,
    mut send: impl FnMut(CaptureChunk),
) {
    // Times opened again since the microphone last stayed open CAPTURE_LASTED, and the wait
    // before the next time.
    let mut reopens: u32 = 0;
    let mut wait = Duration::ZERO;
    loop {
        let lasted = tokio::time::sleep(CAPTURE_LASTED);
        tokio::pin!(lasted);
        loop {
            tokio::select! {
                chunk = chunks.recv() => match chunk {
                    Some(chunk) => send(chunk),
                    None => break,
                },
                () = &mut lasted, if !wait.is_zero() => {
                    if reopens > 1 {
                        info!(stream, reopens, "microphone stayed open 10 s after being opened again {reopens} times");
                    }
                    reopens = 0;
                    wait = Duration::ZERO;
                }
            }
        }
        if !wait.is_zero() {
            tokio::time::sleep(wait).await;
        }
        let Some(next) = reopen() else {
            return;
        };
        chunks = next;
        reopens = reopens.saturating_add(1);
        // `AudioInput::open` also succeeds while SDL's audio is down (the sound server went
        // away): the microphone then waits for a device, and carplay-media says when it has
        // one.
        match reopens {
            1 => info!(
                stream,
                "microphone opened again (it waits for a device while SDL's audio is down)"
            ),
            2 => info!(
                stream,
                "microphone closed again within 10 s; opening it again less and less often, up \
                 to every 4 s"
            ),
            _ => debug!(stream, reopens, waited = ?wait, "microphone opened again"),
        }
        wait = wait.saturating_mul(2).clamp(REOPEN_WAIT, REOPEN_WAIT_MAX);
    }
}

/// Updates the finger slots and returns the report to send, if the event is valid.
fn touch_report(
    fingers: &mut [Touch; hid::MAX_FINGERS],
    event: TouchEvent,
) -> Option<[u8; hid::TOUCH_REPORT_LEN]> {
    let slot = fingers.get_mut(usize::from(event.finger))?;
    *slot = Touch {
        down: event.down,
        x: event.x,
        y: event.y,
    };
    Some(hid::touchscreen_report(fingers))
}

/// The knob key a window key plays.
fn knob_key(key: NavKey) -> Option<KnobKey> {
    Some(match key {
        NavKey::Up => KnobKey::Up,
        NavKey::Down => KnobKey::Down,
        NavKey::Left => KnobKey::Left,
        NavKey::Right => KnobKey::Right,
        NavKey::RotateLeft => KnobKey::RotateLeft,
        NavKey::RotateRight => KnobKey::RotateRight,
        NavKey::Select => KnobKey::Select,
        NavKey::Back => KnobKey::Back,
        _ => return None,
    })
}

fn send_key(handle: &SessionHandle, key: Key) {
    debug!(?key, "key");
    let knob = |state: KnobState| {
        handle.send_hid_report(hid::uuid::KNOB, &hid::knob_report(state));
        handle.send_hid_report(hid::uuid::KNOB, &hid::knob_report(KnobState::default()));
    };
    let media = |button: MediaButton| {
        handle.send_hid_report(
            hid::uuid::MEDIA_BUTTONS,
            &hid::media_buttons_report(Some(button)),
        );
        handle.send_hid_report(hid::uuid::MEDIA_BUTTONS, &hid::media_buttons_report(None));
    };
    match key {
        Key::Home => knob(KnobState {
            home: true,
            ..KnobState::default()
        }),
        Key::Back => knob(KnobState {
            back: true,
            ..KnobState::default()
        }),
        Key::Siri => {
            handle.request_siri(SiriAction::ButtonDown);
            handle.request_siri(SiriAction::ButtonUp);
        }
        Key::PlayPause => media(MediaButton::PlayPause),
        Key::NextTrack => media(MediaButton::Next),
        Key::PreviousTrack => media(MediaButton::Previous),
        _ => {}
    }
}

pub(crate) fn video_codec(codec: Codec) -> VideoCodec {
    match codec {
        Codec::H264 => VideoCodec::H264,
        Codec::Hevc => VideoCodec::Hevc,
    }
}

/// How far playback may run behind the packets, to ride out Wi-Fi jitter
/// ([`PlayoutRange::for_stream`], shared with the Android app).
fn playout_range(stream: &AudioStreamInfo) -> PlayoutRange {
    PlayoutRange::for_stream(
        &stream.audio_type,
        stream.stream_type == stream_type::MAIN_HIGH_AUDIO,
        stream.latency_ms,
    )
}

/// The playback format for a stream, or `None` if it cannot be played.
fn playback_format(stream: &AudioStreamInfo) -> Option<AudioFormat> {
    let WireFormat {
        codec,
        sample_rate,
        channels,
        bits_per_sample,
    } = stream.format;
    let (codec, default_frames) = match codec {
        WireCodec::Pcm if bits_per_sample == 16 => (AudioCodec::PcmS16Be, sample_rate / 100),
        WireCodec::Pcm if bits_per_sample == 24 => (AudioCodec::PcmS24Be, sample_rate / 100),
        // AirPlay's ALAC frame length, used when SETUP gives none.
        WireCodec::Alac if bits_per_sample == 16 => (AudioCodec::Alac16, 352),
        WireCodec::Alac if bits_per_sample == 24 => (AudioCodec::Alac24, 352),
        WireCodec::AacLc => (AudioCodec::AacLc, 1024),
        WireCodec::AacEld => (AudioCodec::AacEld, 480),
        WireCodec::Opus => (AudioCodec::Opus, sample_rate / 50),
        _ => return None,
    };
    let format = AudioFormat {
        codec,
        sample_rate,
        channels,
        frames_per_packet: stream.frames_per_packet.unwrap_or(default_frames),
    };
    format.validate().ok().map(|()| format)
}

/// The phone's ramp time, at most 10 s; none when it is not a number (`clamp` keeps a NaN,
/// and `Duration::from_secs_f64` panics on one).
fn ramp(duration_ms: f64) -> Duration {
    Duration::try_from_secs_f64((duration_ms / 1000.0).clamp(0.0, 10.0)).unwrap_or_default()
}

#[allow(clippy::cast_possible_truncation)]
fn clamp_f32(db: f64) -> f32 {
    db.clamp(-96.0, 0.0) as f32
}

#[derive(Debug)]
enum AudioCommand {
    Open {
        stream: StreamId,
        format: AudioFormat,
        duckable: bool,
        playout: PlayoutRange,
    },
    Packet {
        stream: StreamId,
        /// RTP timestamp, in samples at the stream's rate.
        timestamp: u32,
        payload: Bytes,
    },
    Close {
        stream: StreamId,
    },
    CloseAll,
    Duck {
        gain: f32,
        ramp: Duration,
    },
    /// Report what each stream is playing here.
    Clock(Arc<PlaybackClock>),
}

/// Decodes and plays audio on its own thread, so codec work never stalls the session.
#[derive(Debug)]
struct AudioWorker {
    commands: std_mpsc::Sender<AudioCommand>,
}

impl AudioWorker {
    fn spawn() -> Self {
        let (commands, rx) = std_mpsc::channel();
        let spawned = std::thread::Builder::new()
            .name("audio".into())
            .spawn(move || run_audio(&rx));
        if let Err(err) = spawned {
            warn!(%err, "cannot start the audio thread; audio is disabled");
        }
        Self { commands }
    }

    fn send(&self, command: AudioCommand) {
        // The thread only exits when this sender is dropped.
        let _ = self.commands.send(command);
    }
}

fn run_audio(commands: &std_mpsc::Receiver<AudioCommand>) {
    struct Output {
        device: carplay_media::AudioOutput,
        format: AudioFormat,
        playout: PlayoutRange,
        duckable: bool,
        failures: u64,
    }
    /// An output device for a stream; `gain` for a duckable one.
    fn open(
        format: AudioFormat,
        playout: PlayoutRange,
        gain: Option<f32>,
    ) -> Result<carplay_media::AudioOutput, carplay_media::MediaError> {
        let mut device = carplay_media::AudioOutput::open(format)?;
        device.set_playout(playout);
        if let Some(gain) = gain {
            device.set_volume(gain);
        }
        Ok(device)
    }
    let mut outputs: HashMap<StreamId, Output> = HashMap::new();
    let mut duck_gain = 1.0f32;
    let mut clock: Option<Arc<PlaybackClock>> = None;
    while let Ok(command) = commands.recv() {
        match command {
            AudioCommand::Open {
                stream,
                format,
                duckable,
                playout,
            } => match open(format, playout, duckable.then_some(duck_gain)) {
                Ok(device) => {
                    outputs.insert(
                        stream,
                        Output {
                            device,
                            format,
                            playout,
                            duckable,
                            failures: 0,
                        },
                    );
                }
                Err(err) => warn!(%err, ?format, "cannot open audio output"),
            },
            AudioCommand::Packet {
                stream,
                timestamp,
                payload,
            } => {
                let Some(out) = outputs.get_mut(&stream) else {
                    continue;
                };
                let mut pushed = out.device.push(&payload, timestamp);
                if let Err(carplay_media::MediaError::AudioClosed) = pushed {
                    // SDL shut down under the stream, as it does when the window closes, or
                    // lost its device (unplugged, or the sound server went away). After a
                    // window failure the receiver runs on headless: open a device again.
                    match open(out.format, out.playout, out.duckable.then_some(duck_gain)) {
                        Ok(device) => {
                            info!(stream = stream.0, "audio output opened again");
                            out.device = device;
                            pushed = out.device.push(&payload, timestamp);
                        }
                        Err(err) => {
                            warn!(%err, stream = stream.0, "cannot open audio output again; the stream is silent");
                            outputs.remove(&stream);
                            if let Some(clock) = &clock {
                                clock.clear(stream);
                            }
                            continue;
                        }
                    }
                }
                if let Err(err) = pushed {
                    out.failures += 1;
                    if out.failures.is_power_of_two() {
                        debug!(%err, failures = out.failures, "audio packet dropped");
                    }
                }
                if let Some(clock) = &clock {
                    match out.device.heard() {
                        Some(timestamp) => clock.set(
                            stream,
                            Heard {
                                timestamp,
                                at: Instant::now(),
                                sample_rate: out.format.sample_rate,
                            },
                        ),
                        None => clock.clear(stream),
                    }
                }
            }
            AudioCommand::Close { stream } => {
                if let Some(clock) = &clock {
                    clock.clear(stream);
                }
                if let Some(out) = outputs.remove(&stream) {
                    let device = &out.device;
                    let (underruns, dropped) = (device.underruns(), device.dropped_packets());
                    let (late, concealed) = (device.late_packets(), device.concealed());
                    let trimmed = device.trimmed_packets();
                    let max_lead = device.max_lead();
                    let cushion = device.cushion();
                    let jitter = device.jitter();
                    if underruns > 0 || dropped > 0 || late > 0 || !concealed.is_zero() {
                        info!(
                            stream = stream.0,
                            underruns,
                            dropped,
                            late,
                            ?concealed,
                            trimmed,
                            ?max_lead,
                            ?cushion,
                            ?jitter,
                            "audio stream had gaps (network jitter or loss)"
                        );
                    } else {
                        debug!(
                            stream = stream.0,
                            trimmed,
                            ?max_lead,
                            ?cushion,
                            ?jitter,
                            "audio stream closed"
                        );
                    }
                }
            }
            AudioCommand::CloseAll => {
                outputs.clear();
                duck_gain = 1.0;
                if let Some(clock) = &clock {
                    clock.clear_all();
                }
            }
            AudioCommand::Clock(next) => clock = Some(next),
            AudioCommand::Duck { gain, ramp } => {
                duck_gain = gain;
                for out in outputs.values().filter(|o| o.duckable) {
                    out.device.ramp_volume(gain, ramp);
                }
            }
        }
    }
}

#[cfg(all(test, target_os = "linux"))]
mod audio_bench;

#[cfg(test)]
mod tests {
    use std::net::{IpAddr, Ipv4Addr, SocketAddr};

    use super::*;
    use carplay_airplay::audio_format;
    use carplay_airplay::{Receiver, ReceiverServices};
    use carplay_sim::{ControlClient, PhoneIdentity, TimingResponder};
    use tokio::sync::mpsc;

    const LOCALHOST: IpAddr = IpAddr::V4(Ipv4Addr::LOCALHOST);

    /// A receiver for simulated phones, with a knob for input.
    pub(super) fn services() -> ReceiverServices {
        use carplay_airplay::info::{DisplayInfo, ReceiverInfo, SOURCE_VERSION};
        use carplay_hap::{AccessoryIdentity, MemoryPairingStore};

        let identity = Arc::new(AccessoryIdentity::new(
            "2B9A4C7E-1F3D-4E5A-8B6C-0D1E2F3A4B5C",
            [7u8; 32],
        ));
        let info = ReceiverInfo {
            device_id: "02:00:00:00:00:01".parse().unwrap(),
            pairing_id: identity.pairing_id().to_owned(),
            public_key: identity.public_key().to_bytes(),
            name: "Sim Car".into(),
            model: "CarPlay".into(),
            manufacturer: "Test".into(),
            source_version: SOURCE_VERSION.into(),
            firmware_revision: "0.1.0".into(),
            bluetooth_address: None,
            display: DisplayInfo {
                uuid: "e5f7a68d-7b0f-4305-984b-974f677a150b".into(),
                width_pixels: 800,
                height_pixels: 480,
                width_mm: 154,
                height_mm: 92,
                max_fps: 60,
                input: carplay_airplay::info::InputMode::Knob,
            },
            audio_formats: carplay_airplay::info::default_audio_formats(),
            night_mode: false,
            right_hand_drive: false,
            oem_app: None,
        };
        ReceiverServices {
            info,
            identity,
            store: Arc::new(MemoryPairingStore::new()),
            coprocessor: Arc::new(carplay_mfi::testing::coprocessor()),
            // Each test's phone pairs for the first time.
            pairing: carplay_airplay::PairingWindow::new(true),
        }
    }

    /// The keyboard knob, end to end: window keys in, `hidSendReport` and `changeModes` out
    /// on a simulated phone's event channel.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn keyboard_keys_play_the_knob() {
        use carplay_sim::EventClient;
        use plist::{Dictionary, Value};

        let (receiver, mut session_events) = Receiver::bind(services(), 0).unwrap();
        let control = SocketAddr::new(LOCALHOST, receiver.local_addr().unwrap().port());
        let server = tokio::spawn(receiver.serve());

        let phone = PhoneIdentity::generate();
        let mut client = ControlClient::connect(control).await.unwrap();
        let started = tokio::time::timeout(Duration::from_secs(10), async {
            loop {
                let event = session_events.recv().await.unwrap();
                if matches!(event, SessionEvent::Started { .. }) {
                    return event;
                }
            }
        })
        .await
        .unwrap();
        let accessory = client.pair_setup(&phone).await.unwrap();
        client
            .pair_verify(&phone, accessory.public_key)
            .await
            .unwrap();
        client.auth_setup().await.unwrap();
        let shared = *client.shared_secret().unwrap();
        let timing = TimingResponder::spawn(LOCALHOST).await.unwrap();
        let ports = client
            .setup_session(&phone, timing.port(), &[])
            .await
            .unwrap();
        let mut events = EventClient::connect(SocketAddr::new(LOCALHOST, ports.event), &shared)
            .await
            .unwrap();
        // Event commands wait for RECORD.
        client.record().await.unwrap();
        // The next knob report, or the next command of another kind.
        let mut next = async || -> (String, Option<Vec<u8>>) {
            let command: Dictionary =
                tokio::time::timeout(Duration::from_secs(5), events.next_command())
                    .await
                    .unwrap()
                    .unwrap();
            let kind = command
                .get("type")
                .and_then(Value::as_string)
                .unwrap()
                .to_owned();
            if kind == "hidSendReport" {
                assert_eq!(
                    command.get("uuid").and_then(Value::as_string),
                    Some(hid::uuid::KNOB)
                );
            }
            let report = command
                .get("hidReport")
                .and_then(Value::as_data)
                .map(<[u8]>::to_vec);
            (kind, report)
        };
        let knob = |report: [u8; 4]| ("hidSendReport".to_owned(), Some(report.to_vec()));

        let mut media = Media::new(None, false, false);
        media.on_session_event(&started);
        let nav = |key, down| UiEvent::Nav { key, down };

        // Up: a full tilt, centred after the hold time.
        media.on_ui_event(&nav(NavKey::Up, true));
        assert_eq!(next().await, knob([0, 0, 0x81, 0]));
        media.on_ui_event(&nav(NavKey::Up, false));
        let deadline = media.knob_deadline().expect("the tilt centres later");
        tokio::time::sleep_until(deadline.into()).await;
        media.on_knob_timeout();
        assert_eq!(next().await, knob([0, 0, 0, 0]));
        assert_eq!(media.knob_deadline(), None);

        // Right rotates one step (the wheel is relative, so a zero report follows); Enter
        // presses and releases.
        media.on_ui_event(&nav(NavKey::Right, true));
        assert_eq!(next().await, knob([0, 0, 0, 1]));
        assert_eq!(next().await, knob([0, 0, 0, 0]));
        media.on_ui_event(&nav(NavKey::Right, false));
        media.on_ui_event(&nav(NavKey::Select, true));
        assert_eq!(next().await, knob([1, 0, 0, 0]));
        media.on_ui_event(&nav(NavKey::Select, false));
        assert_eq!(next().await, knob([0, 0, 0, 0]));

        // Escape tapped: Back.
        media.on_ui_event(&nav(NavKey::Back, true));
        media.on_ui_event(&nav(NavKey::Back, false));
        assert_eq!(next().await, knob([4, 0, 0, 0]));
        assert_eq!(next().await, knob([0, 0, 0, 0]));

        // Escape held: the receiver's own screen, and the phone is asked for the screen.
        media.on_ui_event(&nav(NavKey::Back, true));
        let deadline = media.knob_deadline().expect("Back held turns into a hold");
        tokio::time::sleep_until(deadline.into()).await;
        media.on_knob_timeout();
        assert!(media.host_screen_open());
        assert_eq!(next().await.0, "changeModes");
        // Letting go sends nothing, and keys do not reach the phone behind the home screen.
        media.on_ui_event(&nav(NavKey::Back, false));
        media.on_ui_event(&nav(NavKey::Down, true));
        assert_eq!(media.knob_deadline(), None);
        media.close_host_screen();
        assert_eq!(next().await.0, "changeModes");

        server.abort();
    }

    /// A finger held on CarPlay when the home screen opens is lifted on the phone first: the
    /// window's release comes after, when touches no longer reach the phone.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_finger_held_when_the_home_screen_opens_is_lifted() {
        use carplay_sim::EventClient;
        use plist::{Dictionary, Value};

        let (receiver, mut session_events) = Receiver::bind(services(), 0).unwrap();
        let control = SocketAddr::new(LOCALHOST, receiver.local_addr().unwrap().port());
        let server = tokio::spawn(receiver.serve());
        let mut media = Media::new(None, false, false);
        let phone = PhoneIdentity::generate();
        let mut client = ControlClient::connect(control).await.unwrap();
        feed_until(&mut media, &mut session_events, started).await;
        let accessory = client.pair_setup(&phone).await.unwrap();
        client
            .pair_verify(&phone, accessory.public_key)
            .await
            .unwrap();
        client.auth_setup().await.unwrap();
        let shared = *client.shared_secret().unwrap();
        let timing = TimingResponder::spawn(LOCALHOST).await.unwrap();
        let ports = client
            .setup_session(&phone, timing.port(), &[])
            .await
            .unwrap();
        let mut events = EventClient::connect(SocketAddr::new(LOCALHOST, ports.event), &shared)
            .await
            .unwrap();
        client.record().await.unwrap();
        // The next command's type, and its touchscreen report if it is one.
        let mut next = async || -> (String, Option<Vec<u8>>) {
            let command: Dictionary =
                tokio::time::timeout(Duration::from_secs(5), events.next_command())
                    .await
                    .unwrap()
                    .unwrap();
            let kind = command.get("type").and_then(Value::as_string).unwrap();
            let touch = (command.get("uuid").and_then(Value::as_string)
                == Some(hid::uuid::TOUCHSCREEN))
            .then(|| command.get("hidReport").and_then(Value::as_data).unwrap());
            (kind.to_owned(), touch.map(<[u8]>::to_vec))
        };

        media.on_ui_event(&UiEvent::Touch(TouchEvent {
            finger: 0,
            x: 100,
            y: 200,
            down: true,
        }));
        let (kind, report) = next().await;
        assert_eq!(kind, "hidSendReport");
        assert_eq!(&report.unwrap()[..6], &[0, 1, 100, 0, 200, 0]);

        media.open_host_screen();
        let (kind, report) = next().await;
        assert_eq!(kind, "hidSendReport", "the finger is lifted first");
        assert_eq!(&report.unwrap()[..6], &[0, 0, 100, 0, 200, 0]);
        assert_eq!(next().await.0, "changeModes");
        // The window's own release, behind the home screen, sends nothing more.
        media.on_ui_event(&UiEvent::Touch(TouchEvent {
            finger: 0,
            x: 100,
            y: 200,
            down: false,
        }));
        media.close_host_screen();
        assert_eq!(next().await.0, "changeModes");

        server.abort();
    }

    /// The microphone's chunks go on to the phone after its capture channel closes under
    /// the device (SDL shut down when the window failed): a device opened again takes over.
    #[tokio::test]
    async fn the_microphone_captures_again_after_its_channel_closes() {
        let chunk = |n: usize| CaptureChunk {
            samples: vec![0; n],
            dropped_before: 0,
        };
        let (first_tx, first) = mpsc::channel(4);
        let (second_tx, second) = mpsc::channel(4);
        let mut spare = Some(second);
        let (sent_tx, mut sent) = mpsc::unbounded_channel();
        let task = tokio::spawn(forward_capture(
            1,
            first,
            move || spare.take(),
            move |chunk: CaptureChunk| sent_tx.send(chunk.samples.len()).unwrap(),
        ));
        let next = async |sent: &mut mpsc::UnboundedReceiver<usize>| {
            tokio::time::timeout(Duration::from_secs(5), sent.recv())
                .await
                .expect("a chunk sent on")
        };
        first_tx.send(chunk(320)).await.unwrap();
        assert_eq!(next(&mut sent).await, Some(320));
        drop(first_tx);
        second_tx.send(chunk(160)).await.unwrap();
        assert_eq!(next(&mut sent).await, Some(160));
        // No device this time: capture ends.
        drop(second_tx);
        tokio::time::timeout(Duration::from_secs(5), task)
            .await
            .expect("capture ends")
            .unwrap();
    }

    /// When a fake microphone was opened.
    type Opened = Arc<Mutex<Vec<tokio::time::Instant>>>;

    /// A fake microphone for [`forward_capture`]: each time it is opened (again), the next
    /// entry of `script` says how long its capture lasts (zero: it closes at once, as a
    /// device lost as soon as it opens); past the end it does not open. Returns the opener
    /// and the times it was opened at.
    fn fake_microphone(
        script: Vec<Duration>,
    ) -> (
        impl FnMut() -> Option<mpsc::Receiver<CaptureChunk>> + Send + 'static,
        Opened,
    ) {
        let mut script = script.into_iter();
        let opened = Arc::new(Mutex::new(Vec::new()));
        let times = opened.clone();
        let open = move || {
            times.lock().unwrap().push(tokio::time::Instant::now());
            let lasts = script.next()?;
            let (tx, rx) = mpsc::channel(1);
            if !lasts.is_zero() {
                tokio::spawn(async move {
                    tokio::time::sleep(lasts).await;
                    drop(tx);
                });
            }
            Some(rx)
        };
        (open, opened)
    }

    /// A channel that is closed already: the first device lost at once.
    fn closed_capture() -> mpsc::Receiver<CaptureChunk> {
        mpsc::channel(1).1
    }

    /// The times between `start` and the first opening and between each opening and the
    /// next, in milliseconds.
    fn gaps_ms(
        start: tokio::time::Instant,
        opened: &Mutex<Vec<tokio::time::Instant>>,
    ) -> Vec<u128> {
        let opened = opened.lock().unwrap();
        std::iter::once(start)
            .chain(opened.iter().copied())
            .zip(opened.iter())
            .map(|(before, at)| at.duration_since(before).as_millis())
            .collect()
    }

    /// A microphone lost each time it opens is opened again at once, then after 0.5 s,
    /// doubling up to 4 s, instead of over and over without a pause.
    #[tokio::test(start_paused = true)]
    async fn a_microphone_that_keeps_closing_is_opened_again_less_and_less_often() {
        let (open, opened) = fake_microphone(vec![Duration::ZERO; 6]);
        let start = tokio::time::Instant::now();
        // The seventh opening fails: capture ends.
        forward_capture(1, closed_capture(), open, drop).await;
        assert_eq!(
            gaps_ms(start, &opened),
            [0, 500, 1000, 2000, 4000, 4000, 4000]
        );
    }

    /// Once a microphone opened again stays open 10 s, the next time it closes it is opened
    /// again at once, and the waits start over from 0.5 s.
    #[tokio::test(start_paused = true)]
    async fn a_microphone_that_stayed_open_is_opened_again_at_once() {
        let (open, opened) = fake_microphone(vec![
            Duration::ZERO,
            Duration::ZERO,
            Duration::from_secs(12),
            Duration::ZERO,
        ]);
        let start = tokio::time::Instant::now();
        forward_capture(1, closed_capture(), open, drop).await;
        assert_eq!(gaps_ms(start, &opened), [0, 500, 1000, 12_000, 500]);
    }

    /// A microphone no longer wanted (its `Microphone` dropped, which aborts the task) stops
    /// while it waits to be opened again, not after.
    #[tokio::test(start_paused = true)]
    async fn a_microphone_waiting_to_be_opened_again_stops_when_dropped() {
        let (open, opened) = fake_microphone(vec![Duration::ZERO; 6]);
        let task = tokio::spawn(forward_capture(1, closed_capture(), open, drop));
        // Opened at 0 and 0.5 s; the next waits until 1.5 s.
        tokio::time::sleep(Duration::from_millis(1000)).await;
        assert_eq!(opened.lock().unwrap().len(), 2);
        task.abort();
        assert!(task.await.unwrap_err().is_cancelled());
        tokio::time::sleep(Duration::from_secs(10)).await;
        assert_eq!(opened.lock().unwrap().len(), 2, "not opened again");
    }

    /// Hands the receiver's events to `media` until one matches `wanted`, and returns that
    /// one's session.
    async fn feed_until(
        media: &mut Media,
        events: &mut mpsc::UnboundedReceiver<SessionEvent>,
        wanted: impl Fn(&SessionEvent) -> Option<SessionId>,
    ) -> SessionId {
        tokio::time::timeout(Duration::from_secs(10), async {
            loop {
                let event = events.recv().await.expect("the receiver's events");
                media.on_session_event(&event);
                if let Some(session) = wanted(&event) {
                    return session;
                }
            }
        })
        .await
        .expect("the event")
    }

    fn started(event: &SessionEvent) -> Option<SessionId> {
        match event {
            SessionEvent::Started { session, .. } => Some(*session),
            _ => None,
        }
    }

    fn set_up(event: &SessionEvent) -> Option<SessionId> {
        match event {
            SessionEvent::Phone { session, .. } => Some(*session),
            _ => None,
        }
    }

    fn verified(event: &SessionEvent) -> Option<SessionId> {
        match event {
            SessionEvent::Verified { session, .. } => Some(*session),
            _ => None,
        }
    }

    fn ended(event: &SessionEvent) -> Option<SessionId> {
        match event {
            SessionEvent::Ended { session, .. } => Some(*session),
            _ => None,
        }
    }

    /// A simulated phone connects and sets up CarPlay; returns its connection and session.
    async fn set_up_carplay(
        media: &mut Media,
        events: &mut mpsc::UnboundedReceiver<SessionEvent>,
        control: SocketAddr,
        timing_port: u16,
    ) -> (ControlClient, SessionId) {
        let phone = PhoneIdentity::generate();
        let mut client = ControlClient::connect(control).await.unwrap();
        let session = feed_until(media, events, started).await;
        let accessory = client.pair_setup(&phone).await.unwrap();
        client
            .pair_verify(&phone, accessory.public_key)
            .await
            .unwrap();
        client.auth_setup().await.unwrap();
        client
            .setup_session(&phone, timing_port, &[])
            .await
            .unwrap();
        assert_eq!(feed_until(media, events, set_up).await, session);
        (client, session)
    }

    /// A connection that opens while a phone runs CarPlay (another phone, a device probing
    /// the network) leaves the screen and the speakers to that phone; the receiver refuses
    /// its SETUP until the phone is gone, and then it takes the screen.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn the_session_that_set_up_carplay_keeps_the_screen() {
        let (receiver, mut events) = Receiver::bind(services(), 0).unwrap();
        let control = SocketAddr::new(LOCALHOST, receiver.local_addr().unwrap().port());
        let server = tokio::spawn(receiver.serve());
        let timing = TimingResponder::spawn(LOCALHOST).await.unwrap();
        let (ui, window) = std_mpsc::channel();
        let mut media = Media::new(Some(ui), false, false);

        let (first, a) = set_up_carplay(&mut media, &mut events, control, timing.port()).await;
        assert_eq!(media.session_id(), Some(a));
        let _ = window.try_iter().count();

        // A connection that says nothing.
        let stray = tokio::net::TcpStream::connect(control).await.unwrap();
        let s = feed_until(&mut media, &mut events, started).await;
        assert_eq!(media.session_id(), Some(a));
        drop(stray);
        assert_eq!(feed_until(&mut media, &mut events, ended).await, s);
        assert_eq!(media.session_id(), Some(a));

        // Another phone, refused while the first runs.
        let other = PhoneIdentity::generate();
        let mut second = ControlClient::connect(control).await.unwrap();
        let b = feed_until(&mut media, &mut events, started).await;
        let accessory = second.pair_setup(&other).await.unwrap();
        second
            .pair_verify(&other, accessory.public_key)
            .await
            .unwrap();
        assert_eq!(feed_until(&mut media, &mut events, verified).await, b);
        second.auth_setup().await.unwrap();
        assert!(
            second
                .setup_session(&other, timing.port(), &[])
                .await
                .is_err()
        );
        assert_eq!(media.session_id(), Some(a));
        assert!(
            !window
                .try_iter()
                .any(|c| matches!(c, UiCommand::EndVideo { .. })),
            "the first phone's picture stays"
        );

        // Once the first phone is gone, the second sets up CarPlay and takes the screen.
        drop(first);
        assert_eq!(feed_until(&mut media, &mut events, ended).await, a);
        assert_eq!(media.session_id(), None);
        second
            .setup_session(&other, timing.port(), &[])
            .await
            .unwrap();
        assert_eq!(feed_until(&mut media, &mut events, set_up).await, b);
        assert_eq!(media.session_id(), Some(b));

        server.abort();
    }

    /// When the CarPlay server stops (the network restarts), its sessions end unreported:
    /// they are put away, and the next server's first session, numbered like the last one,
    /// takes the screen.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_stopped_servers_sessions_are_put_away() {
        let timing = TimingResponder::spawn(LOCALHOST).await.unwrap();
        let (ui, window) = std_mpsc::channel();
        let mut media = Media::new(Some(ui), false, false);
        for _ in 0..2 {
            let (receiver, mut events) = Receiver::bind(services(), 0).unwrap();
            let control = SocketAddr::new(LOCALHOST, receiver.local_addr().unwrap().port());
            let server = tokio::spawn(receiver.serve());
            let (_phone, session) =
                set_up_carplay(&mut media, &mut events, control, timing.port()).await;
            assert_eq!(session, SessionId(1));
            assert_eq!(media.session_id(), Some(session));
            let _ = window.try_iter().count();
            server.abort();
            assert_eq!(media.end_sessions(), Some(session));
            assert_eq!(media.session_id(), None);
            assert!(
                window
                    .try_iter()
                    .any(|c| matches!(c, UiCommand::EndVideo { .. })),
                "the picture is gone"
            );
        }
        assert_eq!(media.end_sessions(), None);
    }

    fn stream(bit: u64, stream_type: i64) -> AudioStreamInfo {
        AudioStreamInfo {
            id: StreamId(1),
            stream_type,
            audio_type: "media".into(),
            format: audio_format::decode(bit).unwrap(),
            frames_per_packet: None,
            latency_ms: None,
            wants_microphone: false,
        }
    }

    #[test]
    fn playout_ranges_follow_the_audio_type() {
        let ms = Duration::from_millis;
        let with_type = |audio_type: &str, kind| AudioStreamInfo {
            audio_type: audio_type.into(),
            ..stream(1 << 15, kind)
        };
        // Music plays at the phone's latency (here none given: 1 s), in step with the
        // picture of a video on the phone.
        assert_eq!(
            playout_range(&with_type("media", 102)),
            PlayoutRange::new(ms(1000), ms(1000))
        );
        assert_eq!(
            playout_range(&with_type("telephony", 100)),
            PlayoutRange::new(ms(40), ms(80))
        );
        assert_eq!(
            playout_range(&with_type("speechRecognition", 100)),
            PlayoutRange::new(ms(40), ms(80))
        );
        assert_eq!(
            playout_range(&with_type("default", 101)),
            PlayoutRange::new(
                carplay_media::DEFAULT_CUSHION,
                carplay_media::DEFAULT_MAX_CUSHION
            )
        );
        // Capped by the latency the phone allows in SETUP.
        let tight = AudioStreamInfo {
            latency_ms: Some(30),
            ..with_type("telephony", 100)
        };
        assert_eq!(playout_range(&tight), PlayoutRange::new(ms(30), ms(30)));
        let music = AudioStreamInfo {
            latency_ms: Some(1000),
            ..with_type("media", 102)
        };
        assert_eq!(playout_range(&music), PlayoutRange::new(ms(1000), ms(1000)));
    }

    #[test]
    fn maps_wire_formats_to_playback() {
        // Bit 15: PCM 48 kHz stereo 16-bit.
        let pcm = playback_format(&stream(1 << 15, 102)).unwrap();
        assert_eq!(pcm.codec, AudioCodec::PcmS16Be);
        assert_eq!((pcm.sample_rate, pcm.channels), (48_000, 2));
        // Bit 17: PCM 48 kHz stereo 24-bit.
        let pcm24 = playback_format(&stream(1 << 17, 102)).unwrap();
        assert_eq!(pcm24.codec, AudioCodec::PcmS24Be);
        assert_eq!(pcm24.bytes_per_frame(), 6);
        // Bit 21: ALAC 48 kHz stereo 24-bit.
        let alac = playback_format(&stream(1 << 21, 102)).unwrap();
        assert_eq!(alac.codec, AudioCodec::Alac24);
        assert_eq!((alac.sample_rate, alac.frames_per_packet), (48_000, 352));
    }

    #[test]
    fn touch_reports_track_each_finger() {
        let mut fingers = [Touch::default(); hid::MAX_FINGERS];
        let report = touch_report(
            &mut fingers,
            TouchEvent {
                finger: 0,
                x: 100,
                y: 200,
                down: true,
            },
        )
        .unwrap();
        assert_eq!(&report[..6], &[0, 1, 100, 0, 200, 0]);
        let report = touch_report(
            &mut fingers,
            TouchEvent {
                finger: 1,
                x: 0x0102,
                y: 5,
                down: true,
            },
        )
        .unwrap();
        assert_eq!(&report[..6], &[0, 1, 100, 0, 200, 0]);
        assert_eq!(&report[6..], &[1, 1, 2, 1, 5, 0]);
        assert!(
            touch_report(
                &mut fingers,
                TouchEvent {
                    finger: 2,
                    x: 0,
                    y: 0,
                    down: true
                }
            )
            .is_none()
        );
    }

    #[test]
    fn ramp_and_gain_are_bounded() {
        assert_eq!(ramp(-5.0), Duration::ZERO);
        assert_eq!(ramp(500.0), Duration::from_millis(500));
        assert_eq!(ramp(1e9), Duration::from_secs(10));
        // `durationMs` as the phone may send it: a real NaN, or a string that parses to one.
        assert_eq!(ramp(f64::NAN), Duration::ZERO);
        assert_eq!(ramp("nan".parse().unwrap()), Duration::ZERO);
        assert_eq!(ramp(f64::INFINITY), Duration::from_secs(10));
        assert!((clamp_f32(-200.0) - -96.0).abs() < f32::EPSILON);
        assert!((clamp_f32(6.0)).abs() < f32::EPSILON);
    }
}
