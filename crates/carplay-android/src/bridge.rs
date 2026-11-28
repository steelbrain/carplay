//! The JNI boundary: `rs.carplay.receiver.Native` functions the app calls, and the sink that
//! calls back into the app's `NativeCallbacks` object.
//!
//! Callbacks run on four threads this module starts per receiver, each attached to the JVM
//! once: control events and Bluetooth writes, video, audio, and log lines. Ordering holds
//! within each (a video configuration before its frames, an audio stream's open before its
//! packets, a Bluetooth write before the close). Video frames have a bounded queue
//! ([`video_queue`]): when the app falls behind, frames are dropped and the receiver asks the
//! phone for a key frame.
//!
//! JNI exports must not be name-mangled, which the workspace's `unsafe_code` lint counts as
//! unsafe; this module allows that and contains no `unsafe` blocks. Each export runs its body
//! in [`guard`], so a panic never unwinds into the JVM.
#![allow(unsafe_code)]

use std::path::Path;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::mpsc::{self, Receiver as StdReceiver, Sender, SyncSender};
use std::sync::{Arc, LazyLock, Mutex, OnceLock, PoisonError};
use std::time::{Duration, Instant};

use bytes::Bytes;
use jni::objects::{GlobalRef, JByteArray, JClass, JObject, JString, JValue};
use jni::sys::{jboolean, jfloat, jint, jlong, jstring};
use jni::{JNIEnv, JavaVM};

use crate::config::{Config, DisplayConfig};
use crate::home::{self, TouchAction, with_host};
use crate::input::{Key, TouchInput, knob_key};
use crate::logging;
use crate::output::{Event, Output, Sink};
use crate::playout::{self, Playouts};
use crate::runtime::{Input, Receiver};
use crate::state::State;

/// Video frames queued for the app before new ones are dropped (about a second at 60 fps).
const VIDEO_QUEUE: usize = 60;
/// Log lines queued before new ones are dropped.
const LOG_QUEUE: usize = 2000;

static RECEIVER: Mutex<Option<Receiver>> = Mutex::new(None);
/// The playout of every stream the app plays; lives apart from the receiver so the app's
/// audio threads can finish with it after a stop.
static PLAYOUTS: LazyLock<Playouts> = LazyLock::new(Playouts::default);
static VM: OnceLock<JavaVM> = OnceLock::new();

fn with_receiver(f: impl FnOnce(&Receiver)) {
    if let Some(receiver) = RECEIVER
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .as_ref()
    {
        f(receiver);
    }
}

fn send(input: Input) {
    with_receiver(|receiver| receiver.send(input));
}

/// Whether a JNI call threw (`GetStringUTFChars`, `NewStringUTF` or `NewGlobalRef` out of
/// memory) and the exception is pending: JNI then allows no other call but a few cleanup
/// ones (CheckJNI aborts the app), and the call must return for the app to see it thrown.
fn pending(env: &JNIEnv<'_>) -> bool {
    env.exception_check().unwrap_or(false)
}

/// A string argument; `None` for null, or when it or an earlier conversion threw.
fn string(env: &mut JNIEnv<'_>, value: &JString<'_>) -> Option<String> {
    if pending(env) {
        return None;
    }
    env.get_string(value).ok().map(Into::into)
}

fn bytes(env: &JNIEnv<'_>, array: &JByteArray<'_>, length: jint) -> Option<Vec<u8>> {
    let mut data = env.convert_byte_array(array).ok()?;
    data.truncate(usize::try_from(length).ok()?);
    Some(data)
}

fn new_string(env: &mut JNIEnv<'_>, value: &str) -> jstring {
    env.new_string(value)
        .map_or(std::ptr::null_mut(), JString::into_raw)
}

/// What a call that returns an error message says when it panicked.
const PANICKED: &str = "the native library panicked (see the log)";
/// The same for a call that answers in JSON.
const PANICKED_JSON: &str = r#"{"error": "the native library panicked (see the log)"}"#;

/// Runs the body of a JNI call. A panic must not unwind into the JVM, where Rust aborts the
/// whole app: the panic hook logs it ([`logging::install`]) and the call returns `fallback`.
fn guard<T>(fallback: T, body: impl FnOnce() -> T) -> T {
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(body)).unwrap_or(fallback)
}

/// [`guard`] for a call that returns text (`None`: `null`); a panic returns `fallback`. When
/// a JNI call in `body` threw, the call returns `null` and the app gets the exception.
fn guard_text<'local>(
    env: &mut JNIEnv<'local>,
    fallback: &str,
    body: impl FnOnce(&mut JNIEnv<'local>) -> Option<String>,
) -> jstring {
    let text = guard(Some(fallback.to_owned()), || body(env));
    match text {
        Some(text) if !pending(env) => new_string(env, &text),
        _ => std::ptr::null_mut(),
    }
}

/// Where the receiver puts video for the app: the configuration, frames and the stop, in
/// order. Frames go in only while fewer than [`VIDEO_QUEUE`] wait; the configuration and the
/// stop always do, so an app that falls behind loses frames, never the configuration its
/// decoder needs or the stop that ends the picture.
#[derive(Debug, Clone)]
pub struct VideoSender {
    outputs: Sender<Output>,
    /// Frames queued and not taken yet.
    frames: Arc<AtomicUsize>,
}

/// The app's end of the video queue.
#[derive(Debug)]
pub struct VideoReceiver {
    outputs: StdReceiver<Output>,
    frames: Arc<AtomicUsize>,
}

/// A new video queue.
pub fn video_queue() -> (VideoSender, VideoReceiver) {
    let (outputs, rx) = mpsc::channel();
    let frames = Arc::new(AtomicUsize::new(0));
    let sender = VideoSender {
        outputs,
        frames: frames.clone(),
    };
    (
        sender,
        VideoReceiver {
            outputs: rx,
            frames,
        },
    )
}

impl VideoSender {
    /// Queues a video output. `false` if it was a frame the full queue dropped, or the app's
    /// end is gone.
    pub fn send(&self, output: Output) -> bool {
        let frame = matches!(output, Output::VideoFrame { .. });
        if frame && self.frames.fetch_add(1, Ordering::Relaxed) >= VIDEO_QUEUE {
            self.frames.fetch_sub(1, Ordering::Relaxed);
            return false;
        }
        let sent = self.outputs.send(output).is_ok();
        if frame && !sent {
            self.frames.fetch_sub(1, Ordering::Relaxed);
        }
        sent
    }
}

impl VideoReceiver {
    /// The next video output, waiting for it; `None` once every sender is gone and the queue
    /// is empty.
    pub fn recv(&self) -> Option<Output> {
        let output = self.outputs.recv().ok()?;
        if matches!(output, Output::VideoFrame { .. }) {
            self.frames.fetch_sub(1, Ordering::Relaxed);
        }
        Some(output)
    }
}

/// The sink that hands outputs to the dispatch threads.
struct JniSink {
    control: Sender<Output>,
    video: VideoSender,
    audio: Sender<Output>,
    log: SyncSender<Output>,
}

impl Sink for JniSink {
    fn send(&self, output: Output) -> bool {
        match output {
            Output::VideoConfig { .. }
            | Output::VideoFrame { .. }
            | Output::Event(Event::VideoStop) => self.video.send(output),
            Output::AudioOpen(_)
            | Output::Audio { .. }
            | Output::Event(Event::AudioClose { .. } | Event::Duck { .. }) => {
                self.audio.send(output).is_ok()
            }
            Output::Log { .. } => self.log.try_send(output).is_ok(),
            Output::Event(_) | Output::BluetoothWrite { .. } | Output::Artwork(_) => {
                self.control.send(output).is_ok()
            }
        }
    }
}

impl JniSink {
    fn start(vm: &'static JavaVM, callbacks: &GlobalRef) -> std::io::Result<Self> {
        let (control, control_rx) = mpsc::channel();
        let (video, video_rx) = video_queue();
        let (audio, audio_rx) = mpsc::channel();
        let (log, log_rx) = mpsc::sync_channel(LOG_QUEUE);
        let spawn = |name: &str, next: Box<dyn FnMut() -> Option<Output> + Send>| {
            let callbacks = callbacks.clone();
            std::thread::Builder::new()
                .name(name.to_owned())
                .spawn(move || dispatch(vm, &callbacks, next))
        };
        spawn("carplay-events", Box::new(move || control_rx.recv().ok()))?;
        spawn("carplay-video", Box::new(move || video_rx.recv()))?;
        spawn("carplay-audio", Box::new(move || audio_rx.recv().ok()))?;
        spawn("carplay-log", Box::new(move || log_rx.recv().ok()))?;
        Ok(Self {
            control,
            video,
            audio,
            log,
        })
    }
}

/// Delivers outputs until every sender is gone (`next` gives `None`).
fn dispatch(vm: &JavaVM, callbacks: &GlobalRef, mut next: impl FnMut() -> Option<Output>) {
    let Ok(mut env) = vm.attach_current_thread_permanently() else {
        return;
    };
    while let Some(output) = next() {
        let result = env.with_local_frame(8, |env| deliver(env, callbacks.as_obj(), output));
        if result.is_err() && env.exception_check().unwrap_or(false) {
            let _ = env.exception_describe();
            let _ = env.exception_clear();
        }
    }
}

fn byte_array<'a>(env: &mut JNIEnv<'a>, data: &[u8]) -> jni::errors::Result<JObject<'a>> {
    Ok(JObject::from(env.byte_array_from_slice(data)?))
}

fn optional_array<'a>(
    env: &mut JNIEnv<'a>,
    data: Option<&Vec<u8>>,
) -> jni::errors::Result<JObject<'a>> {
    match data {
        Some(data) => byte_array(env, data),
        None => Ok(JObject::null()),
    }
}

fn deliver(env: &mut JNIEnv<'_>, cb: &JObject<'_>, output: Output) -> jni::errors::Result<()> {
    match output {
        Output::Event(event) => {
            let json = JObject::from(env.new_string(event.to_json())?);
            env.call_method(
                cb,
                "onEvent",
                "(Ljava/lang/String;)V",
                &[JValue::Object(&json)],
            )?;
        }
        Output::Log { priority, message } => {
            let message = JObject::from(env.new_string(message)?);
            env.call_method(
                cb,
                "onLog",
                "(ILjava/lang/String;)V",
                &[JValue::Int(priority), JValue::Object(&message)],
            )?;
        }
        Output::VideoConfig {
            config,
            width,
            height,
        } => {
            let mime = JObject::from(env.new_string(config.mime)?);
            let csd0 = byte_array(env, &config.csd0)?;
            let csd1 = optional_array(env, config.csd1.as_ref())?;
            env.call_method(
                cb,
                "onVideoConfig",
                "(Ljava/lang/String;[B[BII)V",
                &[
                    JValue::Object(&mime),
                    JValue::Object(&csd0),
                    JValue::Object(&csd1),
                    JValue::Int(i32::from(width)),
                    JValue::Int(i32::from(height)),
                ],
            )?;
        }
        Output::VideoFrame { data, pts_us } => {
            let data = byte_array(env, &data)?;
            env.call_method(
                cb,
                "onVideoFrame",
                "([BJ)V",
                &[JValue::Object(&data), JValue::Long(pts_us)],
            )?;
        }
        Output::AudioOpen(open) => {
            let mime = JObject::from(env.new_string(open.mime)?);
            let csd0 = optional_array(env, open.csd.first())?;
            let csd1 = optional_array(env, open.csd.get(1))?;
            let csd2 = optional_array(env, open.csd.get(2))?;
            let audio_type = JObject::from(env.new_string(&open.audio_type)?);
            env.call_method(
                cb,
                "onAudioOpen",
                "(JLjava/lang/String;II[B[B[BLjava/lang/String;IZIII)V",
                &[
                    JValue::Long(to_jlong(open.stream)),
                    JValue::Object(&mime),
                    JValue::Int(i32::try_from(open.sample_rate).unwrap_or(i32::MAX)),
                    JValue::Int(i32::from(open.channels)),
                    JValue::Object(&csd0),
                    JValue::Object(&csd1),
                    JValue::Object(&csd2),
                    JValue::Object(&audio_type),
                    JValue::Int(i32::try_from(open.stream_type).unwrap_or(0)),
                    JValue::Bool(jboolean::from(open.duckable)),
                    JValue::Int(i32::try_from(open.clock_rate).unwrap_or(i32::MAX)),
                    JValue::Int(i32::try_from(open.cushion_min_ms).unwrap_or(i32::MAX)),
                    JValue::Int(i32::try_from(open.cushion_max_ms).unwrap_or(i32::MAX)),
                ],
            )?;
        }
        Output::Audio {
            stream,
            data,
            timestamp,
        } => {
            let data = byte_array(env, &data)?;
            env.call_method(
                cb,
                "onAudio",
                "(J[BI)V",
                &[
                    JValue::Long(to_jlong(stream)),
                    JValue::Object(&data),
                    JValue::Int(timestamp.cast_signed()),
                ],
            )?;
        }
        Output::BluetoothWrite { conn, data } => {
            let data = byte_array(env, &data)?;
            env.call_method(
                cb,
                "onBluetoothWrite",
                "(J[B)V",
                &[JValue::Long(to_jlong(conn)), JValue::Object(&data)],
            )?;
        }
        Output::Artwork(data) => {
            let data = match data {
                Some(data) => byte_array(env, &data)?,
                None => JObject::null(),
            };
            env.call_method(cb, "onArtwork", "([B)V", &[JValue::Object(&data)])?;
        }
    }
    Ok(())
}

/// Stream and connection IDs are opaque to the app; the bits are passed through as-is.
#[allow(clippy::cast_possible_wrap)]
fn to_jlong(value: u64) -> jlong {
    value as jlong
}

#[allow(clippy::cast_sign_loss)]
fn from_jlong(value: jlong) -> u64 {
    value as u64
}

/// `{"version": ..., "identity": "development" | "supplied", "commonName": ...}`.
#[unsafe(no_mangle)]
pub extern "system" fn Java_rs_carplay_receiver_Native_version<'local>(
    mut env: JNIEnv<'local>,
    _class: JClass<'local>,
) -> jstring {
    guard_text(&mut env, PANICKED_JSON, |_| {
        let identity = carplay_mfi::embedded::identity().ok();
        let json = serde_json::json!({
            "version": env!("CARGO_PKG_VERSION"),
            "identity": match carplay_mfi::embedded::SOURCE {
                carplay_mfi::embedded::EmbeddedSource::Development => "development",
                carplay_mfi::embedded::EmbeddedSource::Supplied => "supplied",
            },
            "identityDescription": carplay_mfi::embedded::SOURCE.describe(),
            "commonName": identity.as_ref().map(|i| i.common_name().to_owned()),
        });
        Some(json.to_string())
    })
}

/// Starts the receiver. Returns `null`, or why it could not start.
#[unsafe(no_mangle)]
pub extern "system" fn Java_rs_carplay_receiver_Native_start<'local>(
    mut env: JNIEnv<'local>,
    _class: JClass<'local>,
    config: JString<'local>,
    state_dir: JString<'local>,
    callbacks: JObject<'local>,
) -> jstring {
    guard_text(&mut env, PANICKED, |env| {
        start(env, &config, &state_dir, &callbacks)
            .err()
            .map(|err| format!("{err:#}"))
    })
}

fn start(
    env: &mut JNIEnv<'_>,
    config: &JString<'_>,
    state_dir: &JString<'_>,
    callbacks: &JObject<'_>,
) -> anyhow::Result<()> {
    use anyhow::Context as _;
    let config = string(env, config).context("configuration string")?;
    let state_dir = string(env, state_dir).context("state directory string")?;
    if VM.get().is_none() {
        let vm = env.get_java_vm().context("JavaVM")?;
        let _ = VM.set(vm);
    }
    let vm = VM.get().context("JavaVM")?;
    let callbacks = env.new_global_ref(callbacks).context("callbacks")?;
    let mut slot = RECEIVER.lock().unwrap_or_else(PoisonError::into_inner);
    if let Some(previous) = slot.take() {
        PLAYOUTS.set_clock(None);
        previous.stop();
    }
    let config = Config::from_json(&config)?;
    let sink: Arc<dyn Sink> = Arc::new(JniSink::start(vm, &callbacks).context("threads")?);
    logging::install();
    logging::set_sink(Some(sink.clone()), config.verbose);
    match Receiver::start(&config, Path::new(&state_dir), sink) {
        Ok(receiver) => {
            PLAYOUTS.set_clock(Some(receiver.playback_clock()));
            *slot = Some(receiver);
            Ok(())
        }
        Err(err) => {
            tracing::error!("cannot start: {err:#}");
            logging::set_sink(None, false);
            Err(err)
        }
    }
}

/// Stops the receiver (waits up to a few seconds for the session to close).
#[unsafe(no_mangle)]
pub extern "system" fn Java_rs_carplay_receiver_Native_stop<'local>(
    _env: JNIEnv<'local>,
    _class: JClass<'local>,
) {
    guard((), || {
        let receiver = RECEIVER
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .take();
        if let Some(receiver) = receiver {
            PLAYOUTS.set_clock(None);
            receiver.stop();
        }
        logging::set_sink(None, false);
    });
}

/// An RFCOMM connection to an iPhone opened.
#[unsafe(no_mangle)]
pub extern "system" fn Java_rs_carplay_receiver_Native_bluetoothOpened<'local>(
    mut env: JNIEnv<'local>,
    _class: JClass<'local>,
    conn: jlong,
    address: JString<'local>,
) {
    guard((), || {
        if let Some(peer) = string(&mut env, &address) {
            send(Input::BluetoothOpened {
                conn: from_jlong(conn),
                peer,
            });
        }
    });
}

/// Bytes read from an RFCOMM connection (the first `length` bytes of `data`).
#[unsafe(no_mangle)]
pub extern "system" fn Java_rs_carplay_receiver_Native_bluetoothData<'local>(
    env: JNIEnv<'local>,
    _class: JClass<'local>,
    conn: jlong,
    data: JByteArray<'local>,
    length: jint,
) {
    guard((), || {
        if let Some(data) = bytes(&env, &data, length) {
            send(Input::BluetoothData {
                conn: from_jlong(conn),
                data: Bytes::from(data),
            });
        }
    });
}

/// An RFCOMM connection closed.
#[unsafe(no_mangle)]
pub extern "system" fn Java_rs_carplay_receiver_Native_bluetoothClosed<'local>(
    _env: JNIEnv<'local>,
    _class: JClass<'local>,
    conn: jlong,
) {
    guard((), || {
        send(Input::BluetoothClosed {
            conn: from_jlong(conn),
        });
    });
}

/// An iPhone advertised `_carplay-ctrl._tcp`: one socket address per line, IPv6 link-local
/// with a numeric scope (`[fe80::1%12]:7000`).
#[unsafe(no_mangle)]
pub extern "system" fn Java_rs_carplay_receiver_Native_phoneFound<'local>(
    mut env: JNIEnv<'local>,
    _class: JClass<'local>,
    addresses: JString<'local>,
) {
    guard((), || {
        if let Some(addresses) = string(&mut env, &addresses) {
            send(Input::PhoneFound {
                addrs: parse_socket_addrs(&addresses),
            });
        }
    });
}

/// Parses one socket address per line, skipping bad lines.
pub fn parse_socket_addrs(text: &str) -> Vec<std::net::SocketAddr> {
    text.lines()
        .filter_map(|line| line.trim().parse().ok())
        .collect()
}

/// A finger on the CarPlay view (`finger` 0 or 1).
#[unsafe(no_mangle)]
pub extern "system" fn Java_rs_carplay_receiver_Native_touch<'local>(
    _env: JNIEnv<'local>,
    _class: JClass<'local>,
    finger: jint,
    down: jboolean,
    x: jfloat,
    y: jfloat,
    view_width: jint,
    view_height: jint,
) {
    guard((), || {
        let (Ok(finger), Ok(view_width), Ok(view_height)) = (
            u8::try_from(finger),
            u32::try_from(view_width),
            u32::try_from(view_height),
        ) else {
            return;
        };
        send(Input::Touch(TouchInput {
            finger,
            down: down != 0,
            x,
            y,
            view_width,
            view_height,
        }));
    });
}

/// A button pressed and released at once: 3 Siri, 4 play/pause, 5 next, 6 previous.
#[unsafe(no_mangle)]
pub extern "system" fn Java_rs_carplay_receiver_Native_key<'local>(
    _env: JNIEnv<'local>,
    _class: JClass<'local>,
    code: jint,
) {
    guard((), || {
        if let Some(key) = Key::from_code(code) {
            send(Input::Key(key));
        }
    });
}

/// A knob key went down or up: 1 up, 2 down, 3 left, 4 right, 5 rotate left, 6 rotate right,
/// 7 select, 8 back, 9 home.
#[unsafe(no_mangle)]
pub extern "system" fn Java_rs_carplay_receiver_Native_knob<'local>(
    _env: JNIEnv<'local>,
    _class: JClass<'local>,
    code: jint,
    down: jboolean,
) {
    guard((), || {
        if let Some(key) = knob_key(code) {
            send(Input::Knob {
                key,
                down: down != 0,
            });
        }
    });
}

/// The CarPlay screen lost the keys: let go of held knob keys.
#[unsafe(no_mangle)]
pub extern "system" fn Java_rs_carplay_receiver_Native_knobRelease<'local>(
    _env: JNIEnv<'local>,
    _class: JClass<'local>,
) {
    guard((), || send(Input::KnobRelease));
}

/// Microphone audio for a stream (the first `length` bytes): 16-bit little-endian PCM, or one
/// Opus packet, as the stream's `micOpen` event asked.
#[unsafe(no_mangle)]
pub extern "system" fn Java_rs_carplay_receiver_Native_microphone<'local>(
    env: JNIEnv<'local>,
    _class: JClass<'local>,
    stream: jlong,
    pcm: JByteArray<'local>,
    length: jint,
) {
    guard((), || {
        if let Some(data) = bytes(&env, &pcm, length) {
            send(Input::Microphone {
                stream: from_jlong(stream),
                data,
            });
        }
    });
}

/// The user is back from the host screen.
#[unsafe(no_mangle)]
pub extern "system" fn Java_rs_carplay_receiver_Native_returnToCarPlay<'local>(
    _env: JNIEnv<'local>,
    _class: JClass<'local>,
) {
    guard((), || send(Input::ReturnToCarPlay));
}

/// The video surface changed.
#[unsafe(no_mangle)]
pub extern "system" fn Java_rs_carplay_receiver_Native_requestKeyFrame<'local>(
    _env: JNIEnv<'local>,
    _class: JClass<'local>,
) {
    guard((), || send(Input::RequestKeyFrame));
}

/// Day or night appearance on the phone.
#[unsafe(no_mangle)]
pub extern "system" fn Java_rs_carplay_receiver_Native_setNightMode<'local>(
    _env: JNIEnv<'local>,
    _class: JClass<'local>,
    night: jboolean,
) {
    guard((), || send(Input::NightMode(night != 0)));
}

/// Forgets one iPhone: its entry and its CarPlay pairing (ending its session first when it
/// is the connected one). Returns `null`, or why it failed.
#[unsafe(no_mangle)]
pub extern "system" fn Java_rs_carplay_receiver_Native_forgetPhone<'local>(
    mut env: JNIEnv<'local>,
    _class: JClass<'local>,
    state_dir: JString<'local>,
    address: JString<'local>,
) -> jstring {
    guard_text(&mut env, PANICKED, |env| {
        let Some(address) = string(env, &address) else {
            return Some("bad address".to_owned());
        };
        let running = RECEIVER
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .as_ref()
            .map(|r| r.send(Input::ForgetPhone(address.clone())))
            .is_some();
        if running {
            return None;
        }
        let Some(dir) = string(env, &state_dir) else {
            return Some("bad state directory".to_owned());
        };
        State::open(Path::new(&dir))
            .and_then(|state| state.forget_phone(&address))
            .err()
            .map(|err| format!("{err:#}"))
    })
}

/// Disconnect on the home screen: ends the session; the phone is left alone for a while.
#[unsafe(no_mangle)]
pub extern "system" fn Java_rs_carplay_receiver_Native_disconnect<'local>(
    _env: JNIEnv<'local>,
    _class: JClass<'local>,
) {
    guard((), || send(Input::Disconnect));
}

/// The pairing window ("Pair a new iPhone") opened or closed: iPhones with no CarPlay pairing
/// may pair over Wi-Fi only while it is open, and shortly after.
#[unsafe(no_mangle)]
pub extern "system" fn Java_rs_carplay_receiver_Native_pairingWindow<'local>(
    _env: JNIEnv<'local>,
    _class: JClass<'local>,
    open: jboolean,
) {
    guard((), || {
        if let Some(receiver) = RECEIVER
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .as_ref()
        {
            receiver.set_pairing_open(open != 0);
        }
    });
}

/// Paired and known phones: `{"paired": N, "phones": [{"bluetoothAddress", "name",
/// "carplayKey"}]}`, most recent first.
#[unsafe(no_mangle)]
pub extern "system" fn Java_rs_carplay_receiver_Native_knownPhones<'local>(
    mut env: JNIEnv<'local>,
    _class: JClass<'local>,
    state_dir: JString<'local>,
) -> jstring {
    const NONE: &str = r#"{"paired": 0, "phones": []}"#;
    guard_text(&mut env, NONE, |env| {
        let Some(state) = string(env, &state_dir).and_then(|dir| State::open(Path::new(&dir)).ok())
        else {
            return Some(NONE.to_owned());
        };
        let phones: Vec<_> = state
            .known_phones()
            .into_iter()
            .map(|p| {
                let key = p
                    .pairing_id
                    .as_deref()
                    .is_some_and(|id| state.has_pairing(id));
                serde_json::json!({
                    "bluetoothAddress": p.bluetooth_address,
                    "name": p.name,
                    "carplayKey": key,
                })
            })
            .collect();
        let json = serde_json::json!({ "paired": state.paired_count(), "phones": phones });
        Some(json.to_string())
    })
}

/// Starts the adaptive playout of an audio stream the app is about to play, with the range and
/// RTP clock its `onAudioOpen` gave. Returns the handle for the other `playout*` calls.
#[unsafe(no_mangle)]
pub extern "system" fn Java_rs_carplay_receiver_Native_playoutOpen<'local>(
    mut env: JNIEnv<'local>,
    _class: JClass<'local>,
    stream: jlong,
    audio_type: JString<'local>,
    min_ms: jint,
    max_ms: jint,
    clock_rate: jint,
) -> jlong {
    // 0 is no handle: the other calls admit and queue everything for it.
    guard(0, || {
        let audio_type = string(&mut env, &audio_type).unwrap_or_default();
        let millis = |value: jint| Duration::from_millis(u64::try_from(value).unwrap_or(0));
        let range = carplay_media::PlayoutRange::new(millis(min_ms), millis(max_ms));
        let clock_rate = u32::try_from(clock_rate).unwrap_or(0);
        to_jlong(PLAYOUTS.open(from_jlong(stream), &audio_type, range, clock_rate))
    })
}

/// The app (re)opened the stream's `AudioTrack`, whose playback head moves in steps of about
/// `period_us`.
#[unsafe(no_mangle)]
pub extern "system" fn Java_rs_carplay_receiver_Native_playoutDevice<'local>(
    _env: JNIEnv<'local>,
    _class: JClass<'local>,
    handle: jlong,
    period_us: jlong,
) {
    guard((), || {
        let period = Duration::from_micros(u64::try_from(period_us).unwrap_or(0));
        PLAYOUTS.device(from_jlong(handle), period);
    });
}

/// Whether a packet with this RTP timestamp is still wanted (decode it) or old (skip it).
#[unsafe(no_mangle)]
pub extern "system" fn Java_rs_carplay_receiver_Native_playoutAdmit<'local>(
    _env: JNIEnv<'local>,
    _class: JClass<'local>,
    handle: jlong,
    timestamp: jint,
) -> jboolean {
    guard(jboolean::from(true), || {
        jboolean::from(PLAYOUTS.admit(from_jlong(handle), timestamp.cast_unsigned()))
    })
}

/// What to do with a decoded packet (the first `length` bytes of `pcm`, 16-bit little-endian
/// at `rate` with `channels`), with `queued_us` of audio still in the `AudioTrack`: `-1` drop
/// it, `0` write it, or the microseconds of silence to write before it.
#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments)] // The JNI signature.
pub extern "system" fn Java_rs_carplay_receiver_Native_playoutPacket<'local>(
    env: JNIEnv<'local>,
    _class: JClass<'local>,
    handle: jlong,
    timestamp: jint,
    queued_us: jlong,
    pcm: JByteArray<'local>,
    length: jint,
    channels: jint,
    rate: jint,
) -> jlong {
    // A panic queues the packet as it is, as for an unknown handle.
    guard(0, || {
        let now = Instant::now();
        let Some(pcm) = bytes(&env, &pcm, length) else {
            return 0;
        };
        let action = PLAYOUTS.packet(
            from_jlong(handle),
            now,
            timestamp.cast_unsigned(),
            Duration::from_micros(u64::try_from(queued_us).unwrap_or(0)),
            &pcm,
            u32::try_from(channels).unwrap_or(1),
            u32::try_from(rate).unwrap_or(0),
        );
        playout::encode(action)
    })
}

/// The stream ended: logs what its playout did (cushion, jitter, underruns, drops).
#[unsafe(no_mangle)]
pub extern "system" fn Java_rs_carplay_receiver_Native_playoutClose<'local>(
    _env: JNIEnv<'local>,
    _class: JClass<'local>,
    handle: jlong,
) {
    guard((), || {
        if let Some(summary) = PLAYOUTS.close(from_jlong(handle)) {
            summary.log();
        }
    });
}

/// The CarPlay screen for a display description (the `display` object of the
/// configuration): `{"width", "height", "widthMm", "heightMm"}` or `{"error"}`.
#[unsafe(no_mangle)]
pub extern "system" fn Java_rs_carplay_receiver_Native_displayMode<'local>(
    mut env: JNIEnv<'local>,
    _class: JClass<'local>,
    display: JString<'local>,
) -> jstring {
    guard_text(&mut env, PANICKED_JSON, |env| {
        let json = string(env, &display).map_or_else(
            || serde_json::json!({ "error": "bad string" }),
            |text| display_mode(&text),
        );
        Some(json.to_string())
    })
}

/// Which network to hand the iPhone in shared-network mode, from what the app sees of the
/// network it is on (JSON, see [`crate::shared::SharedRequest`]): the network as JSON, or
/// `{"error": ...}` in words for the user.
#[unsafe(no_mangle)]
pub extern "system" fn Java_rs_carplay_receiver_Native_sharedNetwork<'local>(
    mut env: JNIEnv<'local>,
    _class: JClass<'local>,
    request: JString<'local>,
) -> jstring {
    guard_text(&mut env, PANICKED_JSON, |env| {
        let json = string(env, &request)
            .and_then(|text| serde_json::from_str::<crate::shared::SharedRequest>(&text).ok())
            .map_or_else(
                || serde_json::json!({ "error": "bad shared-network request" }),
                |request| crate::shared::select(&request),
            );
        Some(json.to_string())
    })
}

/// Shared-network mode: the user typed the home network's name or password, or chose to go
/// on without the password, after the iPhone did not give them (`skipped`).
#[unsafe(no_mangle)]
pub extern "system" fn Java_rs_carplay_receiver_Native_sharedSettings<'local>(
    mut env: JNIEnv<'local>,
    _class: JClass<'local>,
    ssid: JString<'local>,
    passphrase: JString<'local>,
    skipped: jboolean,
) {
    guard((), || {
        // Not set: an empty string. One that cannot be read (out of memory) is not taken for
        // an empty one.
        let (Some(ssid), Some(passphrase)) =
            (string(&mut env, &ssid), string(&mut env, &passphrase))
        else {
            return;
        };
        send(Input::SharedSettings {
            ssid,
            passphrase,
            passphrase_skipped: skipped != 0,
        });
    });
}

/// Android's locale (`null`: none) and the Language setting (`null`: Automatic), when the app
/// starts, when Android's configuration changes and when the setting is saved (see
/// [`crate::language`]). Returns the code of the language they resolve to (`"fr"`).
#[unsafe(no_mangle)]
pub extern "system" fn Java_rs_carplay_receiver_Native_setLanguage<'local>(
    mut env: JNIEnv<'local>,
    _class: JClass<'local>,
    system_locale: JString<'local>,
    setting: JString<'local>,
) -> jstring {
    guard_text(&mut env, "en", |env| {
        let system_locale = string(env, &system_locale);
        let setting = string(env, &setting);
        let language = crate::language::set(system_locale.as_deref(), setting.as_deref());
        Some(language.code().to_owned())
    })
}

/// The catalog message `key` in the app's language, with its placeholders' values from
/// `args`, a JSON object or `null` (see [`crate::language::text`]); an empty string for a key
/// the catalog lacks.
#[unsafe(no_mangle)]
pub extern "system" fn Java_rs_carplay_receiver_Native_text<'local>(
    mut env: JNIEnv<'local>,
    _class: JClass<'local>,
    key: JString<'local>,
    args: JString<'local>,
) -> jstring {
    guard_text(&mut env, "", |env| {
        let key = string(env, &key)?;
        let args = string(env, &args);
        Some(crate::language::text(&key, args.as_deref()))
    })
}

/// The home screen's model (`home::ModelJson`). Returns `null` when it took it, or why not.
#[unsafe(no_mangle)]
pub extern "system" fn Java_rs_carplay_receiver_Native_homeModel<'local>(
    mut env: JNIEnv<'local>,
    _class: JClass<'local>,
    json: JString<'local>,
) -> jstring {
    guard_text(&mut env, PANICKED, |env| {
        let Some(json) = string(env, &json) else {
            return Some("bad string".to_owned());
        };
        with_host(|host| host.set_model_json(&json))
            .err()
            .map(|err| format!("home screen model: {err}"))
    })
}

/// `GLSurfaceView.Renderer.onSurfaceCreated`, on the GL thread. Returns `null`, or why the
/// screen cannot be painted.
#[unsafe(no_mangle)]
pub extern "system" fn Java_rs_carplay_receiver_Native_homeSurfaceCreated<'local>(
    mut env: JNIEnv<'local>,
    _class: JClass<'local>,
) -> jstring {
    guard_text(&mut env, PANICKED, |_| home::surface_created().err())
}

/// `onSurfaceChanged`: the surface's size in pixels.
#[unsafe(no_mangle)]
pub extern "system" fn Java_rs_carplay_receiver_Native_homeSurfaceChanged<'local>(
    _env: JNIEnv<'local>,
    _class: JClass<'local>,
    width: jint,
    height: jint,
) {
    guard((), || {
        let size = (u32::try_from(width), u32::try_from(height));
        if let (Ok(width), Ok(height)) = size {
            with_host(|host| host.resize(width, height));
        }
    });
}

/// `onDrawFrame`, on the GL thread: draws a frame and returns `home::FrameJson`.
#[unsafe(no_mangle)]
pub extern "system" fn Java_rs_carplay_receiver_Native_homeDraw<'local>(
    mut env: JNIEnv<'local>,
    _class: JClass<'local>,
) -> jstring {
    // A frame with no actions that asks for no repaint.
    guard_text(&mut env, "{}", |_| Some(home::draw()))
}

/// The first finger on the home screen: `MotionEvent` action (down 0, up 1, move 2, cancel
/// 3) and position in surface pixels.
#[unsafe(no_mangle)]
pub extern "system" fn Java_rs_carplay_receiver_Native_homeTouch<'local>(
    _env: JNIEnv<'local>,
    _class: JClass<'local>,
    action: jint,
    x: jfloat,
    y: jfloat,
) {
    guard((), || {
        if let Some(action) = TouchAction::from_android(action) {
            with_host(|host| host.touch(action, x, y));
        }
    });
}

/// A key on the home screen (`KeyEvent` key code, down or up, repeat, character, Shift).
/// Returns whether the screen uses it.
#[unsafe(no_mangle)]
pub extern "system" fn Java_rs_carplay_receiver_Native_homeKey<'local>(
    _env: JNIEnv<'local>,
    _class: JClass<'local>,
    code: jint,
    down: jboolean,
    repeat: jboolean,
    unicode: jint,
    shift: jboolean,
) -> jboolean {
    guard(jboolean::from(false), || {
        let unicode = u32::try_from(unicode).unwrap_or(0);
        let used = with_host(|host| host.key(code, down != 0, repeat != 0, unicode, shift != 0));
        jboolean::from(used)
    })
}

/// CarPlay took the screen: back to the main page, unsaved edits dropped.
#[unsafe(no_mangle)]
pub extern "system" fn Java_rs_carplay_receiver_Native_homeReset<'local>(
    _env: JNIEnv<'local>,
    _class: JClass<'local>,
) {
    guard((), || with_host(home::Host::reset));
}

/// Whether a physical keyboard is attached.
#[unsafe(no_mangle)]
pub extern "system" fn Java_rs_carplay_receiver_Native_homePhysicalKeyboard<'local>(
    _env: JNIEnv<'local>,
    _class: JClass<'local>,
    present: jboolean,
) {
    guard((), || {
        with_host(|host| host.set_physical_keyboard(present != 0));
    });
}

/// See [`Java_rs_carplay_receiver_Native_displayMode`].
pub fn display_mode(json: &str) -> serde_json::Value {
    let mode = serde_json::from_str::<DisplayConfig>(json)
        .map_err(anyhow::Error::from)
        .and_then(|display| display.mode());
    match mode {
        Ok(mode) => serde_json::to_value(mode).unwrap_or_default(),
        Err(err) => serde_json::json!({ "error": format!("{err:#}") }),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn socket_addresses_with_scopes_parse() {
        let addrs = parse_socket_addrs("[fe80::1%12]:7000\n192.168.49.20:7000\nnonsense\n");
        assert_eq!(addrs.len(), 2);
        let std::net::SocketAddr::V6(v6) = addrs[0] else {
            panic!("IPv6 first");
        };
        assert_eq!(v6.scope_id(), 12);
        assert_eq!(addrs[1].port(), 7000);
    }

    /// An app that falls behind loses frames, not the configuration its decoder needs or the
    /// stop that ends the picture (both were dropped with the frames once the queue was full),
    /// and those keep their place among the frames.
    #[test]
    fn a_full_video_queue_drops_only_frames() {
        let (video, queue) = video_queue();
        let frame = |pts_us| Output::VideoFrame {
            data: Bytes::new(),
            pts_us,
        };
        let config = || Output::VideoConfig {
            config: crate::video::DecoderConfig {
                mime: "video/avc",
                csd0: vec![0, 0, 0, 1, 0x67],
                csd1: Some(vec![0, 0, 0, 1, 0x68]),
                nal_length_size: 4,
            },
            width: 800,
            height: 480,
        };
        let full = i64::try_from(VIDEO_QUEUE).unwrap();
        for pts in 0..full {
            assert!(video.send(frame(pts)));
        }
        assert!(!video.send(frame(-1)), "a frame past the queue is dropped");
        assert!(video.send(Output::Event(Event::VideoStop)));
        assert!(video.send(config()));
        // The app takes a frame: one more fits.
        assert!(matches!(
            queue.recv(),
            Some(Output::VideoFrame { pts_us: 0, .. })
        ));
        assert!(video.send(frame(full)));
        assert!(!video.send(frame(-1)));
        drop(video);
        let rest: Vec<String> = std::iter::from_fn(|| queue.recv())
            .map(|output| match output {
                Output::VideoFrame { pts_us, .. } => pts_us.to_string(),
                Output::VideoConfig { .. } => "config".to_owned(),
                Output::Event(Event::VideoStop) => "stop".to_owned(),
                other => format!("{other:?}"),
            })
            .collect();
        let mut expected: Vec<String> = (1..full).map(|pts| pts.to_string()).collect();
        expected.extend(["stop".to_owned(), "config".to_owned(), full.to_string()]);
        assert_eq!(rest, expected);
    }

    #[test]
    fn a_panic_in_a_call_gives_its_fallback() {
        assert_eq!(guard(-1, || 1), 1);
        assert_eq!(guard(-1, || panic!("a bug")), -1);
    }

    #[test]
    fn display_mode_json() {
        let mode =
            display_mode(r#"{"widthPixels": 1024, "heightPixels": 600, "xdpi": 170, "ydpi": 170}"#);
        assert_eq!(mode["width"], 1024);
        assert_eq!(mode["heightMm"], 90);
        assert!(display_mode("{}").get("error").is_some());
    }
}
