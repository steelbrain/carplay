//! End to end: a simulated iPhone drives the receiver over localhost through pairing,
//! `/auth-setup`, session and stream SETUP, media, commands and teardown.

use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::sync::Arc;
use std::time::{Duration, Instant};

use carplay_airplay::info::{DisplayInfo, ReceiverInfo, SOURCE_VERSION, default_audio_formats};
use carplay_airplay::playback::{Heard, PlaybackClock};
use carplay_airplay::rtsp::{self, Request};
use carplay_airplay::session::{SessionEvent, SessionHandle, SessionId, StreamId};
use carplay_airplay::timing::NtpTime;
use carplay_airplay::{PairingWindow, Receiver, ReceiverServices, hid};
use carplay_hap::client::ClientError;
use carplay_hap::{AccessoryIdentity, ControllerPairing, MemoryPairingStore, PairingStore};
use carplay_mfi::{Coprocessor, testing};
use carplay_sim::{
    AudioSender, ControlClient, EventClient, PhoneIdentity, ScreenSender, SimError,
    TimingResponder, TunnelClient,
};
use p256::ecdsa::Signature;
use p256::ecdsa::signature::hazmat::PrehashVerifier;
use plist::{Dictionary, Value};
use tokio::sync::mpsc::UnboundedReceiver;

const LOCALHOST: IpAddr = IpAddr::V4(Ipv4Addr::LOCALHOST);
const DISPLAY_UUID: &str = "e5f7a68d-7b0f-4305-984b-974f677a150b";
const PCM_16K_MONO: u64 = 1 << 4;
const SCREEN_STREAM_ID: i64 = -6_917_529_027_641_081_856;
const AUDIO_STREAM_ID: i64 = 4_242_424_242;

struct Harness {
    control: SocketAddr,
    events: UnboundedReceiver<SessionEvent>,
    identity: Arc<AccessoryIdentity>,
    server: tokio::task::JoinHandle<()>,
    playback: Arc<PlaybackClock>,
    /// Open from the start ([`start_receiver`]), so every phone may pair, or not
    /// ([`start_receiver_closed`]).
    pairing: PairingWindow,
    store: Arc<MemoryPairingStore>,
}

impl Drop for Harness {
    fn drop(&mut self) {
        self.server.abort();
    }
}

fn start_receiver() -> Harness {
    start_receiver_with(|receiver| receiver)
}

/// [`start_receiver`], with the receiver configured by `configure` (its time limits).
fn start_receiver_with(configure: impl FnOnce(Receiver) -> Receiver) -> Harness {
    start_receiver_signing_with(Arc::new(testing::coprocessor()), configure)
}

/// [`start_receiver_with`], with `coprocessor` for `/auth-setup`.
fn start_receiver_signing_with(
    coprocessor: Arc<dyn Coprocessor>,
    configure: impl FnOnce(Receiver) -> Receiver,
) -> Harness {
    start_receiver_pairing(PairingWindow::new(true), coprocessor, configure)
}

/// A receiver whose pairing window has not opened: phones it has no pairing for may not
/// pair until [`Harness::pairing`] opens.
fn start_receiver_closed() -> Harness {
    start_receiver_pairing(
        PairingWindow::default(),
        Arc::new(testing::coprocessor()),
        |receiver| receiver,
    )
}

/// [`start_receiver_signing_with`], with the pairing window `pairing`.
fn start_receiver_pairing(
    pairing: PairingWindow,
    coprocessor: Arc<dyn Coprocessor>,
    configure: impl FnOnce(Receiver) -> Receiver,
) -> Harness {
    let _ = tracing_subscriber::fmt()
        .with_test_writer()
        .with_env_filter("debug")
        .try_init();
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
        bluetooth_address: Some("02:00:00:00:00:02".parse().unwrap()),
        display: DisplayInfo {
            uuid: DISPLAY_UUID.into(),
            width_pixels: 800,
            height_pixels: 480,
            width_mm: 154,
            height_mm: 92,
            max_fps: 60,
            input: carplay_airplay::info::InputMode::default(),
        },
        audio_formats: default_audio_formats(),
        night_mode: false,
        right_hand_drive: false,
        oem_app: None,
    };
    let store = Arc::new(MemoryPairingStore::new());
    let services = ReceiverServices {
        info,
        identity: identity.clone(),
        store: store.clone(),
        coprocessor,
        pairing: pairing.clone(),
    };
    let (receiver, events) = Receiver::bind(services, 0).expect("bind receiver");
    let receiver = configure(receiver);
    let port = receiver.local_addr().unwrap().port();
    let playback = receiver.playback_clock();
    let server = tokio::spawn(receiver.serve());
    Harness {
        control: SocketAddr::new(LOCALHOST, port),
        events,
        identity,
        server,
        playback,
        pairing,
        store,
    }
}

/// Waits for the first event matching `wanted`, skipping others (audio packets, etc.).
async fn expect_event(
    events: &mut UnboundedReceiver<SessionEvent>,
    what: &str,
    wanted: impl Fn(&SessionEvent) -> bool,
) -> SessionEvent {
    let deadline = Duration::from_secs(10);
    tokio::time::timeout(deadline, async {
        loop {
            let event = events.recv().await.expect("event channel closed");
            if wanted(&event) {
                return event;
            }
        }
    })
    .await
    .unwrap_or_else(|_| panic!("timed out waiting for {what}"))
}

/// Waits for a command of type `kind` on the event channel, skipping others.
async fn expect_command(events: &mut EventClient, kind: &str) -> Dictionary {
    tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            let command = events.next_command().await.expect("event channel");
            if command.get("type").and_then(Value::as_string) == Some(kind) {
                return command;
            }
        }
    })
    .await
    .unwrap_or_else(|_| panic!("timed out waiting for {kind}"))
}

/// Asserts that `time` (NTP 32.32) is on the phone's clock: between `from` and `to`, read from
/// it, give or take the timing exchange's error. The phone's clock has a base of its own, so a
/// receiver that reports its own clock instead is off by decades.
fn assert_on_phone_clock(what: &str, time: u64, from: NtpTime, to: NtpTime) {
    const SLACK_NS: i128 = 500_000_000;
    let time = NtpTime(time);
    assert!(
        time.diff_nanos(from) >= -SLACK_NS && to.diff_nanos(time) >= -SLACK_NS,
        "{what} {time:?} is not on the phone's clock ({from:?} to {to:?})"
    );
}

/// Pairs (setup + verify) and checks the MFi proof; returns the client and the session handle.
async fn pair(harness: &mut Harness, phone: &PhoneIdentity) -> (ControlClient, SessionHandle) {
    let mut client = ControlClient::connect(harness.control).await.unwrap();
    // This connection's session, not one an earlier connection started.
    let local = client.local_addr().unwrap();
    let SessionEvent::Started { handle, .. } = expect_event(
        &mut harness.events,
        "Started",
        |e| matches!(e, SessionEvent::Started { peer, .. } if *peer == local),
    )
    .await
    else {
        unreachable!()
    };

    let accessory = client.pair_setup(phone).await.expect("pair-setup");
    assert_eq!(accessory.id, harness.identity.pairing_id().as_bytes());
    assert_eq!(
        accessory.public_key,
        harness.identity.public_key().to_bytes()
    );

    client
        .pair_verify(phone, accessory.public_key)
        .await
        .expect("pair-verify");
    let controller = phone.id.clone();
    expect_event(
        &mut harness.events,
        "Verified",
        |e| matches!(e, SessionEvent::Verified { controller: id, .. } if *id == controller),
    )
    .await;

    let proof = client.auth_setup().await.expect("auth-setup");
    assert_eq!(proof.certificate, testing::CERTIFICATE_PKCS7);
    let signature = Signature::from_slice(&proof.signature).expect("64-byte r||s");
    testing::identity()
        .verifying_key()
        .verify_prehash(&proof.signed_digest, &signature)
        .expect("auth-setup signature verifies against the MFi certificate key");
    (client, handle)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn full_session() {
    let mut harness = start_receiver();
    let phone = PhoneIdentity::generate();
    let (mut client, handle) = pair(&mut harness, &phone).await;
    let shared = *client.shared_secret().expect("verified");

    // Session SETUP.
    let timing = TimingResponder::spawn(LOCALHOST).await.unwrap();
    let ports = client
        .setup_session(&phone, timing.port(), &["viewAreas"])
        .await
        .expect("session SETUP");
    assert_eq!(ports.enabled_features, vec!["viewAreas".to_owned()]);
    match expect_event(&mut harness.events, "Phone", |e| {
        matches!(e, SessionEvent::Phone { .. })
    })
    .await
    {
        SessionEvent::Phone { info, .. } => {
            assert_eq!(info.device_id.as_deref(), Some(phone.bluetooth_id.as_str()));
            assert_eq!(info.model.as_deref(), Some("iPhone17,1"));
        }
        _ => unreachable!(),
    }
    let mut events = EventClient::connect(SocketAddr::new(LOCALHOST, ports.event), &shared)
        .await
        .expect("event channel");

    // /info over the encrypted channel.
    let info = client.info().await.expect("/info");
    assert_eq!(
        info.get("deviceID").and_then(Value::as_string),
        Some("02:00:00:00:00:01")
    );

    // Screen.
    let screen_port = client
        .setup_screen(SCREEN_STREAM_ID, DISPLAY_UUID)
        .await
        .expect("screen SETUP");
    let mut screen = ScreenSender::connect(
        SocketAddr::new(LOCALHOST, screen_port),
        &shared,
        SCREEN_STREAM_ID,
    )
    .await
    .unwrap();
    let avcc = [
        1u8, 0x64, 0, 0x1f, 0xff, 0xe1, 0, 4, 0x67, 0x64, 0, 0x1f, 1, 0, 4, 0x68, 0xee, 0x3c, 0x80,
    ];
    screen.send_config(&avcc, 800.0, 480.0).await.unwrap();
    match expect_event(&mut harness.events, "VideoConfig", |e| {
        matches!(e, SessionEvent::VideoConfig { .. })
    })
    .await
    {
        SessionEvent::VideoConfig { record, .. } => assert_eq!(&record[..], &avcc[..]),
        _ => unreachable!(),
    }
    let frame = [0u8, 0, 0, 5, 0x65, 0x88, 0x84, 0x00, 0x33];
    screen.send_frame(&frame, 0x1234_5678_9abc).await.unwrap();
    match expect_event(&mut harness.events, "VideoFrame", |e| {
        matches!(e, SessionEvent::VideoFrame { .. })
    })
    .await
    {
        SessionEvent::VideoFrame {
            data, timestamp, ..
        } => {
            assert_eq!(&data[..], &frame[..]);
            assert_eq!(timestamp, 0x1234_5678_9abc);
        }
        _ => unreachable!(),
    }
    // iOS 27 can send the same configuration again after the first frame. Passing it on
    // would reset the decoder, and the frames after it (no key frame among them) would
    // decode to nothing.
    screen.send_config(&avcc, 800.0, 480.0).await.unwrap();
    screen.send_frame(&frame, 0x1234_5678_9abd).await.unwrap();
    let next = expect_event(&mut harness.events, "VideoConfig or VideoFrame", |e| {
        matches!(
            e,
            SessionEvent::VideoConfig { .. } | SessionEvent::VideoFrame { .. }
        )
    })
    .await;
    assert!(
        matches!(
            next,
            SessionEvent::VideoFrame {
                timestamp: 0x1234_5678_9abd,
                ..
            }
        ),
        "{next:?}"
    );

    // Main audio.
    let (audio_port, _control_port) = client
        .setup_audio(100, "default", AUDIO_STREAM_ID, PCM_16K_MONO)
        .await
        .expect("audio SETUP");
    match expect_event(&mut harness.events, "AudioStarted", |e| {
        matches!(e, SessionEvent::AudioStarted { .. })
    })
    .await
    {
        SessionEvent::AudioStarted { stream, .. } => {
            assert_eq!(stream.audio_type, "default");
            assert_eq!(stream.format.sample_rate, 16_000);
            assert_eq!(stream.format.channels, 1);
        }
        _ => unreachable!(),
    }
    let mut audio = AudioSender::new(
        SocketAddr::new(LOCALHOST, audio_port),
        &shared,
        AUDIO_STREAM_ID,
        100,
    )
    .await
    .unwrap();
    let pcm: Vec<u8> = (0u8..=255).collect();
    // UDP: send a few in case the first is raced by the receiver's socket setup.
    for i in 0..3u32 {
        audio.send(i * 128, &pcm).await.unwrap();
    }
    match expect_event(&mut harness.events, "Audio", |e| {
        matches!(e, SessionEvent::Audio { .. })
    })
    .await
    {
        SessionEvent::Audio { payload, .. } => assert_eq!(&payload[..], &pcm[..]),
        _ => unreachable!(),
    }

    // RECORD releases the queued requestUI/forceKeyFrame onto the event channel.
    client.record().await.expect("RECORD");
    expect_command(&mut events, "requestUI").await;
    expect_command(&mut events, "forceKeyFrame").await;

    // A phone command arrives as an event.
    let mut modes = Dictionary::new();
    modes.insert("screen".into(), "controller".into());
    client.command("modesChanged", modes).await.unwrap();
    match expect_event(&mut harness.events, "ModesChanged", |e| {
        matches!(e, SessionEvent::ModesChanged { .. })
    })
    .await
    {
        SessionEvent::ModesChanged { modes, .. } => {
            assert_eq!(
                modes.get("screen").and_then(Value::as_string),
                Some("controller")
            );
        }
        _ => unreachable!(),
    }
    let mut bt = Dictionary::new();
    bt.insert("deviceID".into(), phone.bluetooth_id.clone().into());
    client.command("disableBluetooth", bt).await.unwrap();
    match expect_event(&mut harness.events, "DisableBluetooth", |e| {
        matches!(e, SessionEvent::DisableBluetooth { .. })
    })
    .await
    {
        SessionEvent::DisableBluetooth { device_id, .. } => {
            assert_eq!(device_id, phone.bluetooth_id);
        }
        _ => unreachable!(),
    }

    // Touch input goes out flat on the event channel.
    let report = [1u8, 0x10, 0x00, 0x20, 0x00];
    handle.send_hid_report(hid::uuid::TOUCHSCREEN, &report);
    let command = expect_command(&mut events, "hidSendReport").await;
    assert!(
        command.get("params").is_none(),
        "hidSendReport is sent flat"
    );
    assert_eq!(
        command.get("uuid").and_then(Value::as_string),
        Some(hid::uuid::TOUCHSCREEN)
    );
    assert_eq!(
        command.get("hidReport").and_then(Value::as_data),
        Some(&report[..])
    );

    // /feedback: nothing heard yet, then what the audio output reports, carried on to now
    // and timed on the phone's clock (the timing exchange has run against the responder).
    assert_eq!(
        client.feedback_streams().await.expect("/feedback"),
        Vec::<Dictionary>::new()
    );
    let audio_id = StreamId(u64::try_from(AUDIO_STREAM_ID).unwrap());
    let heard_at = Instant::now();
    harness.playback.set(
        audio_id,
        Heard {
            timestamp: 16_000,
            at: heard_at,
            sample_rate: 16_000,
        },
    );
    let (streams, asked, answered) = tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            let asked = timing.now();
            let streams = client.feedback_streams().await.expect("/feedback");
            if !streams.is_empty() {
                return (streams, asked, timing.now());
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    })
    .await
    .expect("a /feedback reply with streams once the clocks are synchronized");
    let elapsed = heard_at.elapsed();
    assert_eq!(streams.len(), 1, "{streams:?}");
    let entry = &streams[0];
    assert_eq!(entry.get("type"), Some(&Value::Integer(100.into())));
    assert_eq!(entry.get("sr"), Some(&Value::Real(16_000.0)));
    assert_eq!(
        entry.get("streamConnectionID"),
        Some(&Value::Integer(AUDIO_STREAM_ID.into()))
    );
    let sample_time = entry
        .get("sampleTime")
        .and_then(Value::as_unsigned_integer)
        .unwrap();
    let most = 16_000 + elapsed.as_micros() * 16 / 1000 + 1;
    assert!(
        (16_000..=u64::try_from(most).unwrap()).contains(&sample_time),
        "{sample_time} after {elapsed:?}"
    );
    let timestamp = entry
        .get("timestamp")
        .and_then(Value::as_unsigned_integer)
        .unwrap();
    assert_on_phone_clock("/feedback timestamp", timestamp, asked, answered);
    assert!(
        entry
            .get("timestampRawNs")
            .and_then(Value::as_unsigned_integer)
            .is_some()
    );
    harness.playback.clear(audio_id);

    // So are touches, now that the clocks are synchronized.
    let sent = timing.now();
    handle.send_hid_report(hid::uuid::TOUCHSCREEN, &report);
    let command = expect_command(&mut events, "hidSendReport").await;
    let timestamp = command
        .get("timestamp")
        .and_then(Value::as_unsigned_integer)
        .expect("hidSendReport carries the phone's time once synchronized");
    assert_on_phone_clock("hidSendReport timestamp", timestamp, sent, timing.now());

    // Tear the screen down, then the session.
    client.teardown(Some(110)).await.expect("screen TEARDOWN");
    expect_event(&mut harness.events, "VideoStopped", |e| {
        matches!(e, SessionEvent::VideoStopped { .. })
    })
    .await;
    client.teardown(None).await.expect("session TEARDOWN");
    expect_event(&mut harness.events, "AudioStopped", |e| {
        matches!(e, SessionEvent::AudioStopped { .. })
    })
    .await;
    drop(client);
    expect_event(&mut harness.events, "Ended", |e| {
        matches!(e, SessionEvent::Ended { .. })
    })
    .await;
}

#[tokio::test]
async fn requests_before_pairing_are_refused() {
    let harness = start_receiver();
    let mut client = ControlClient::connect(harness.control).await.unwrap();
    let phone = PhoneIdentity::generate();
    match client.setup_session(&phone, 1, &[]).await {
        Err(SimError::Status { status: 403, .. }) => {}
        other => panic!("expected 403, got {other:?}"),
    }
    match client.info().await {
        Err(SimError::Status { status: 403, .. }) => {}
        other => panic!("expected 403, got {other:?}"),
    }
}

/// Only the connection holding the session may send large bodies. Before its session SETUP a
/// phone sends a few hundred bytes at a time, and any number of connections may stay there
/// (anyone may connect, and pair transiently), so a body over 64 KiB closes the connection.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn only_the_sessions_connection_may_send_large_bodies() {
    const LIMIT: usize = 64 * 1024;
    let mut harness = start_receiver();
    let set_parameter = |len: usize| {
        Request::new("SET_PARAMETER", "/", "RTSP/1.0")
            .with_body(rtsp::CONTENT_TYPE_OCTETS, vec![0xA5; len])
    };
    // Before pairing: a body at the limit is read and answered (403), one over it is not.
    let mut client = ControlClient::connect(harness.control).await.unwrap();
    assert_eq!(
        client.request(set_parameter(LIMIT)).await.unwrap().status,
        403
    );
    assert!(client.request(set_parameter(LIMIT + 1)).await.is_err());
    // Paired, without a session: the same.
    let (mut client, _handle) = pair(&mut harness, &PhoneIdentity::generate()).await;
    assert_eq!(
        client.request(set_parameter(LIMIT)).await.unwrap().status,
        200
    );
    assert!(client.request(set_parameter(LIMIT + 1)).await.is_err());
    // The session's connection: larger bodies too, and the small limit again once the session
    // is torn down.
    let phone = PhoneIdentity::generate();
    let (mut client, _handle) = pair(&mut harness, &phone).await;
    client.setup_session(&phone, 1, &[]).await.unwrap();
    assert_eq!(
        client.request(set_parameter(1 << 20)).await.unwrap().status,
        200
    );
    client.teardown(None).await.unwrap();
    assert!(client.request(set_parameter(LIMIT + 1)).await.is_err());
}

/// The receiver seals a session's commands on the event channel under a key that comes from
/// the pair-verify secret alone, counting nonces from zero on each connection to the channel.
/// A second session SETUP on the same control connection sealed its commands under the
/// first session's (key, nonce) pairs; it is refused and the connection closed, so that the
/// phone connects again and pair-verifies with a fresh secret.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_second_session_never_reuses_the_event_channels_nonces() {
    let mut harness = start_receiver();
    let phone = PhoneIdentity::generate();
    let (mut client, handle) = pair(&mut harness, &phone).await;
    let shared = *client.shared_secret().expect("verified");
    // What the receiver sealed the event channel's commands under: its key, and each frame's
    // nonce counter on its connection (the phone's decryptor counts along).
    let key = *carplay_hap::keys::events(&shared).encrypt;
    let mut sealed = std::collections::HashSet::new();
    let mut command_on_a_new_event_channel = async |client: &mut ControlClient, port: u16| {
        let mut events = EventClient::connect(SocketAddr::new(LOCALHOST, port), &shared)
            .await
            .unwrap();
        client.record().await.unwrap();
        handle.force_key_frame();
        tokio::time::timeout(Duration::from_secs(5), events.next_command())
            .await
            .expect("a command")
            .expect("opened with the key at nonce 0");
        assert!(
            sealed.insert((key, 0u64)),
            "the event channel's key sealed a second frame under nonce 0"
        );
    };
    let ports = client.setup_session(&phone, 1, &[]).await.unwrap();
    command_on_a_new_event_channel(&mut client, ports.event).await;
    client.teardown(None).await.unwrap();
    match client.setup_session(&phone, 1, &[]).await {
        Ok(ports) => command_on_a_new_event_channel(&mut client, ports.event).await,
        Err(SimError::Status { status, .. }) => assert_eq!(status, 455),
        Err(err) => panic!("{err}"),
    }
    assert!(client.info().await.is_err(), "the connection is closed");
}

/// The development coprocessor, which panics once `armed`: a handler made to panic.
#[derive(Debug)]
struct PanicSwitch {
    inner: carplay_mfi::SoftwareCoprocessor,
    armed: Arc<std::sync::atomic::AtomicBool>,
}

impl Coprocessor for PanicSwitch {
    fn certificate(&self) -> &[u8] {
        self.inner.certificate()
    }

    fn sign_digest(&self, digest: &[u8]) -> Result<Vec<u8>, carplay_mfi::Error> {
        assert!(
            !self.armed.load(std::sync::atomic::Ordering::SeqCst),
            "a handler made to panic"
        );
        self.inner.sign_digest(digest)
    }
}

/// A panic in the task of the connection holding the session gives the session slot back and
/// ends the session: nothing did, and every phone after it was refused (453) until the
/// receiver restarted.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_panic_in_the_sessions_connection_gives_the_session_slot_back() {
    let armed = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let coprocessor = PanicSwitch {
        inner: testing::coprocessor(),
        armed: armed.clone(),
    };
    let mut harness = start_receiver_signing_with(Arc::new(coprocessor), |receiver| receiver);
    let phone = PhoneIdentity::generate();
    let (mut client, handle) = pair(&mut harness, &phone).await;
    client.setup_session(&phone, 1, &[]).await.unwrap();
    armed.store(true, std::sync::atomic::Ordering::SeqCst);
    assert!(client.auth_setup().await.is_err(), "its task panicked");
    expect_event(
        &mut harness.events,
        "Ended",
        |e| matches!(e, SessionEvent::Ended { session, .. } if *session == handle.id()),
    )
    .await;
    armed.store(false, std::sync::atomic::Ordering::SeqCst);
    let (mut client, _) = pair(&mut harness, &phone).await;
    client
        .setup_session(&phone, 1, &[])
        .await
        .expect("the session slot is free");
}

/// Opens a control connection that sends nothing; returns once the receiver has it.
async fn connect_quiet(harness: &mut Harness) -> tokio::net::TcpStream {
    let stream = tokio::net::TcpStream::connect(harness.control)
        .await
        .unwrap();
    let local = stream.local_addr().unwrap();
    expect_event(
        &mut harness.events,
        "Started",
        |e| matches!(e, SessionEvent::Started { peer, .. } if *peer == local),
    )
    .await;
    stream
}

/// Whether the receiver closes `stream` (soon) or leaves it open (for a while).
async fn is_closed(stream: &mut tokio::net::TcpStream, wait: Duration) -> bool {
    use tokio::io::AsyncReadExt as _;
    let mut byte = [0u8; 1];
    matches!(
        tokio::time::timeout(wait, stream.read(&mut byte)).await,
        Ok(Ok(0) | Err(_))
    )
}

/// At most 8 control connections hold no session: each one past that drops the oldest,
/// though not the phone that completed pair-verify against its stored pairing, nor the
/// connection holding the session. Anyone can open them, so otherwise they could take every
/// file descriptor the receiver has.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_flood_of_connections_does_not_push_out_the_phone() {
    let mut harness = start_receiver();
    let phone = PhoneIdentity::generate();
    let (mut client, _handle) = pair(&mut harness, &phone).await;
    let mut flood = Vec::new();
    for _ in 0..20 {
        flood.push(connect_quiet(&mut harness).await);
    }
    // The phone and the 7 newest are left.
    for (index, stream) in flood.iter_mut().enumerate() {
        if index < 13 {
            assert!(
                is_closed(stream, Duration::from_secs(5)).await,
                "{index} dropped"
            );
        } else {
            assert!(
                !is_closed(stream, Duration::from_millis(100)).await,
                "{index} kept"
            );
        }
    }
    client
        .setup_session(&phone, 1, &[])
        .await
        .expect("the phone sets up its session");
    // Holding the session, it is not counted: one more fits beside the 7, the next drops
    // the oldest of them.
    flood.push(connect_quiet(&mut harness).await);
    assert!(!is_closed(&mut flood[13], Duration::from_millis(100)).await);
    flood.push(connect_quiet(&mut harness).await);
    assert!(is_closed(&mut flood[13], Duration::from_secs(5)).await);
    client.info().await.expect("the phone's session goes on");
}

/// Like [`connect_quiet`], from another address than the phone's (127.0.0.1): `[::1]`, or
/// 127.0.0.2 where IPv6 is off (Linux). `None` if neither works here.
async fn connect_quiet_from_elsewhere(harness: &mut Harness) -> Option<tokio::net::TcpStream> {
    let port = harness.control.port();
    let v6 = SocketAddr::new(IpAddr::V6(Ipv6Addr::LOCALHOST), port);
    let stream = if let Ok(stream) = tokio::net::TcpStream::connect(v6).await {
        stream
    } else {
        let socket = tokio::net::TcpSocket::new_v4().ok()?;
        socket
            .bind(SocketAddr::new(IpAddr::V4(Ipv4Addr::new(127, 0, 0, 2)), 0))
            .ok()?;
        socket.connect(harness.control).await.ok()?
    };
    let local = stream.local_addr().ok()?;
    expect_event(
        &mut harness.events,
        "Started",
        |e| matches!(e, SessionEvent::Started { peer, .. } if *peer == local),
    )
    .await;
    Some(stream)
}

/// A flood of connections from one address drops its own, not a phone at another address
/// that has paired but not yet completed pair-verify.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_flood_from_one_address_does_not_push_out_a_phone_still_pairing() {
    let mut harness = start_receiver();
    let phone = PhoneIdentity::generate();
    let mut client = ControlClient::connect(harness.control).await.unwrap();
    let local = client.local_addr().unwrap();
    expect_event(
        &mut harness.events,
        "Started",
        |e| matches!(e, SessionEvent::Started { peer, .. } if *peer == local),
    )
    .await;
    let accessory = client.pair_setup(&phone).await.expect("pair-setup");
    let mut flood = Vec::new();
    for _ in 0..20 {
        let Some(stream) = connect_quiet_from_elsewhere(&mut harness).await else {
            eprintln!("skipped: no loopback address but 127.0.0.1 to flood from");
            return;
        };
        flood.push(stream);
    }
    // The phone and the 7 newest are left.
    for (index, stream) in flood.iter_mut().enumerate() {
        if index < 13 {
            assert!(
                is_closed(stream, Duration::from_secs(5)).await,
                "{index} dropped"
            );
        } else {
            assert!(
                !is_closed(stream, Duration::from_millis(100)).await,
                "{index} kept"
            );
        }
    }
    client
        .pair_verify(&phone, accessory.public_key)
        .await
        .expect("the phone completes pair-verify after the flood");
    client
        .setup_session(&phone, 1, &[])
        .await
        .expect("the phone sets up its session");
}

/// A control connection that has not set up a session within the deadline of connecting
/// is closed; one that has is not, however long it lasts.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_connection_without_a_session_setup_is_closed_after_the_deadline() {
    // Room for pairing in a debug build, which takes a few hundred milliseconds.
    const DEADLINE: Duration = Duration::from_secs(2);
    let mut harness = start_receiver_with(|receiver| receiver.with_setup_deadline(DEADLINE));
    let mut quiet = connect_quiet(&mut harness).await;
    let phone = PhoneIdentity::generate();
    let (mut client, _handle) = pair(&mut harness, &phone).await;
    client.setup_session(&phone, 1, &[]).await.unwrap();
    // Paired, without a session.
    let (mut idle, _) = pair(&mut harness, &PhoneIdentity::generate()).await;

    assert!(
        is_closed(&mut quiet, DEADLINE * 2).await,
        "the quiet one is closed"
    );
    let SessionEvent::Ended { reason, .. } = expect_event(&mut harness.events, "Ended", |e| {
        matches!(e, SessionEvent::Ended { .. })
    })
    .await
    else {
        unreachable!()
    };
    assert!(reason.contains("no session SETUP"), "{reason}");
    tokio::time::sleep(DEADLINE).await;
    assert!(
        idle.info().await.is_err(),
        "the paired one without a session is closed"
    );
    client
        .info()
        .await
        .expect("the session's connection stays, past its deadline");
}

/// Opens a control connection that sends requests without end and reads none of the
/// replies, so the receiver is soon left waiting to write one; returns its session and the
/// task sending them.
async fn connect_unread(harness: &mut Harness) -> (SessionId, tokio::task::JoinHandle<()>) {
    use tokio::io::AsyncWriteExt as _;
    let socket = tokio::net::TcpSocket::new_v4().unwrap();
    // A small window, so the replies back up soon.
    socket.set_recv_buffer_size(4096).unwrap();
    let mut stream = socket.connect(harness.control).await.unwrap();
    let local = stream.local_addr().unwrap();
    let SessionEvent::Started { session, .. } = expect_event(
        &mut harness.events,
        "Started",
        |e| matches!(e, SessionEvent::Started { peer, .. } if *peer == local),
    )
    .await
    else {
        unreachable!()
    };
    let requests = tokio::spawn(async move {
        let requests = b"OPTIONS * RTSP/1.0\r\nCSeq: 1\r\n\r\n".repeat(1024);
        while stream.write_all(&requests).await.is_ok() {}
    });
    (session, requests)
}

/// Waits for `session` to end; returns why.
async fn expect_ended(harness: &mut Harness, session: SessionId) -> String {
    let SessionEvent::Ended { reason, .. } = expect_event(
        &mut harness.events,
        "Ended",
        |e| matches!(e, SessionEvent::Ended { session: ended, .. } if *ended == session),
    )
    .await
    else {
        unreachable!()
    };
    reason
}

/// A connection without a session whose peer reads none of its replies is closed at the
/// deadline all the same. The receiver waited to write a reply for as long as the peer
/// left it waiting, and looked at the deadline only between requests.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_connection_reading_no_replies_is_closed_after_the_deadline() {
    const DEADLINE: Duration = Duration::from_secs(2);
    let mut harness = start_receiver_with(|receiver| receiver.with_setup_deadline(DEADLINE));
    let (session, requests) = connect_unread(&mut harness).await;
    let reason = expect_ended(&mut harness, session).await;
    assert!(reason.contains("no session SETUP"), "{reason}");
    requests.abort();
}

/// A connection without a session whose peer reads none of its replies is dropped to make
/// room all the same. The receiver waited to write a reply for as long as the peer left it
/// waiting, and took no command meanwhile: such connections were no longer counted, but
/// stayed, any number of them.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_connection_reading_no_replies_is_dropped_to_make_room() {
    let mut harness = start_receiver();
    let (session, requests) = connect_unread(&mut harness).await;
    // Its replies back up.
    tokio::time::sleep(Duration::from_millis(500)).await;
    let mut others = Vec::new();
    for _ in 0..8 {
        others.push(
            tokio::net::TcpStream::connect(harness.control)
                .await
                .unwrap(),
        );
    }
    let reason = expect_ended(&mut harness, session).await;
    assert!(reason.contains("dropped to make room"), "{reason}");
    requests.abort();
}

#[tokio::test]
async fn pair_verify_with_unknown_phone_fails() {
    let mut harness = start_receiver();
    let mut client = ControlClient::connect(harness.control).await.unwrap();
    let stranger = PhoneIdentity::generate();
    let accessory_key = harness.identity.public_key().to_bytes();
    // HTTP 200 with Error = Authentication (2) in M4, which tells the phone to pair again;
    // not a failed request or a closed connection.
    match client.pair_verify(&stranger, accessory_key).await {
        Err(SimError::Protocol(message)) => {
            assert_eq!(message, ClientError::Accessory(2).to_string());
        }
        other => panic!("expected M4 with the Authentication error, got {other:?}"),
    }
    // A paired phone, on a new connection, verifies without pair-setup.
    let phone = PhoneIdentity::generate();
    let (_client, _handle) = pair(&mut harness, &phone).await;
    let mut again = ControlClient::connect(harness.control).await.unwrap();
    again
        .pair_verify(&phone, accessory_key)
        .await
        .expect("pair-verify with the stored pairing");
    again.info().await.expect("/info after verify");
}

/// A phone can stop CarPlay or leave the network without closing its connections. The
/// session then ends once the phone has sent nothing for the silence limit, so the screen
/// does not keep its last picture; not while `/feedback` keeps coming, and between SETUP and
/// RECORD only after four times as long (the phone may be waiting on its user).
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_phone_that_goes_quiet_ends_the_session() {
    const LIMIT: Duration = Duration::from_millis(800);
    let mut harness = start_receiver_with(|receiver| receiver.with_silence_limit(LIMIT));
    let phone = PhoneIdentity::generate();
    let (mut client, _handle) = pair(&mut harness, &phone).await;
    let shared = *client.shared_secret().expect("verified");
    let timing = TimingResponder::spawn(LOCALHOST).await.unwrap();
    let ports = client
        .setup_session(&phone, timing.port(), &["uiContext"])
        .await
        .unwrap();
    let _events = EventClient::connect(SocketAddr::new(LOCALHOST, ports.event), &shared)
        .await
        .unwrap();
    let ended = |events: &mut UnboundedReceiver<SessionEvent>| {
        std::iter::from_fn(|| events.try_recv().ok())
            .any(|event| matches!(event, SessionEvent::Ended { .. }))
    };

    tokio::time::sleep(LIMIT * 2).await;
    assert!(!ended(&mut harness.events), "ended before RECORD");
    client.record().await.expect("RECORD after a quiet setup");
    for _ in 0..10 {
        tokio::time::sleep(LIMIT / 4).await;
        client.feedback_streams().await.expect("/feedback");
    }
    assert!(!ended(&mut harness.events), "ended while /feedback came");

    // Now nothing, with every connection left open.
    let quiet = Instant::now();
    let SessionEvent::Ended { reason, .. } = expect_event(&mut harness.events, "Ended", |e| {
        matches!(e, SessionEvent::Ended { .. })
    })
    .await
    else {
        unreachable!()
    };
    let waited = quiet.elapsed();
    assert!(
        waited >= LIMIT / 2 && waited < LIMIT * 4,
        "ended {waited:?} after the phone went quiet"
    );
    assert!(reason.contains("nothing from the phone"), "{reason}");
}

/// A phone that vanishes after the session SETUP but before RECORD holds the receiver's one
/// session slot, so that session ends too, after four times the silence limit (the phone may
/// still be waiting on its user then).
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_phone_that_goes_quiet_before_record_ends_the_session_later() {
    const LIMIT: Duration = Duration::from_millis(500);
    let mut harness = start_receiver_with(|receiver| receiver.with_silence_limit(LIMIT));
    let phone = PhoneIdentity::generate();
    let (mut client, _handle) = pair(&mut harness, &phone).await;
    let shared = *client.shared_secret().expect("verified");
    let timing = TimingResponder::spawn(LOCALHOST).await.unwrap();
    let ports = client
        .setup_session(&phone, timing.port(), &["uiContext"])
        .await
        .unwrap();
    let _events = EventClient::connect(SocketAddr::new(LOCALHOST, ports.event), &shared)
        .await
        .unwrap();
    let quiet = Instant::now();
    let SessionEvent::Ended { reason, .. } = expect_event(&mut harness.events, "Ended", |e| {
        matches!(e, SessionEvent::Ended { .. })
    })
    .await
    else {
        unreachable!()
    };
    let waited = quiet.elapsed();
    assert!(
        waited >= LIMIT * 3 && waited < LIMIT * 8,
        "ended {waited:?} after the phone went quiet"
    );
    assert!(reason.contains("nothing from the phone"), "{reason}");
}

/// iOS 27: with `iAPChannel` enabled the phone opens the tunnel and writes its iAP2 there,
/// one data-stream message per packet; it reads the receiver's from `iAPSendMessage`.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn iap2_comes_in_on_the_tunnel_and_goes_out_as_commands() {
    const SEED: i64 = -3_431_997_079_003_895_594;
    const MARKER: [u8; 6] = [0xFF, 0x55, 0x02, 0x00, 0xEE, 0x10];
    let mut harness = start_receiver();
    let phone = PhoneIdentity::generate();
    let (mut client, handle) = pair(&mut harness, &phone).await;
    let shared = *client.shared_secret().expect("verified");
    let timing = TimingResponder::spawn(LOCALHOST).await.unwrap();
    let ports = client
        .setup_session(&phone, timing.port(), &["uiContext", "iAPChannel"])
        .await
        .unwrap();
    assert_eq!(ports.enabled_features, ["iAPChannel"]);
    let mut events = EventClient::connect(SocketAddr::new(LOCALHOST, ports.event), &shared)
        .await
        .unwrap();
    client.record().await.unwrap();
    let port = client.setup_iap2_tunnel(SEED).await.expect("tunnel SETUP");
    let mut tunnel = TunnelClient::connect(SocketAddr::new(LOCALHOST, port), &shared, SEED)
        .await
        .unwrap();
    expect_event(&mut harness.events, "Iap2TunnelOpened", |e| {
        matches!(e, SessionEvent::Iap2TunnelOpened { .. })
    })
    .await;

    // Phone to receiver: a link SYN, say, in its message.
    let syn = [0xFF, 0x5A, 0x00, 0x0D, 0x80, 0x2B, 0x00, 0x00, 0xCE];
    tunnel.send(&syn).await.unwrap();
    match expect_event(&mut harness.events, "Iap2Data", |e| {
        matches!(e, SessionEvent::Iap2Data { .. })
    })
    .await
    {
        SessionEvent::Iap2Data { data, .. } => assert_eq!(&data[..], &syn[..]),
        _ => unreachable!(),
    }

    // Receiver to phone: an `iAPSendMessage` command, though the tunnel is open.
    handle.send_iap2(bytes::Bytes::from_static(&MARKER));
    let sent = loop {
        let command = tokio::time::timeout(Duration::from_secs(5), events.next_command())
            .await
            .expect("iAPSendMessage")
            .unwrap();
        if let Some(data) = carplay_sim::iap2_payload(&command) {
            break data;
        }
    };
    assert_eq!(sent, MARKER);

    client.teardown(Some(130)).await.unwrap();
    expect_event(&mut harness.events, "Iap2TunnelClosed", |e| {
        matches!(e, SessionEvent::Iap2TunnelClosed { .. })
    })
    .await;
}

/// Runs the receiver's iAP2 accessory over the session, as the `carplay` binary does:
/// started on `Iap2TunnelOpened`, fed `Iap2Data`, writing through `send_iap2`.
async fn accessory_bridge(mut events: UnboundedReceiver<SessionEvent>, handle: SessionHandle) {
    use carplay_iap2::accessory::{
        Accessory, AccessoryConfig, LinkProfile, StartSessionInfo, WifiCredentials, WifiSecurity,
    };
    use std::time::Instant;
    let mut config = AccessoryConfig::new("Sim Car", "CarPlay", "Test", "SN-1", [2, 0, 0, 0, 0, 2]);
    config.wifi = Some(WifiCredentials {
        ssid: "SimCar-0001".into(),
        passphrase: "correct horse".into(),
        channel: 36,
        security: WifiSecurity::Wpa2Personal,
    });
    config.start_session = Some(StartSessionInfo {
        ip_addresses: vec![LOCALHOST],
        port: 7000,
        device_id: "02:00:00:00:00:01".into(),
        public_key: vec![0xA5; 32],
        source_version: "320.20".into(),
        sdk_version: None,
        supports_mutual_authentication: None,
    });
    let mut accessory: Option<Accessory> = None;
    loop {
        if let Some(acc) = accessory.as_mut() {
            while let Some(data) = acc.poll_transmit(Instant::now()) {
                handle.send_iap2(data);
            }
            while acc.poll_event().is_some() {}
        }
        let wake = accessory.as_ref().and_then(Accessory::poll_timeout);
        tokio::select! {
            event = events.recv() => match event {
                Some(SessionEvent::Iap2TunnelOpened { .. }) => {
                    let mut acc = Accessory::new(
                        config.clone(),
                        Arc::new(testing::coprocessor()),
                        LinkProfile::ZeroAck,
                    )
                    .unwrap();
                    acc.start(Instant::now());
                    accessory = Some(acc);
                }
                Some(SessionEvent::Iap2Data { data, .. }) => {
                    if let Some(acc) = accessory.as_mut() {
                        acc.handle_input(&data, Instant::now());
                    }
                }
                Some(_) => {}
                None => return,
            },
            () = async {
                match wake {
                    Some(t) => tokio::time::sleep_until(tokio::time::Instant::from_std(t)).await,
                    None => std::future::pending().await,
                }
            } => {
                if let Some(acc) = accessory.as_mut() {
                    acc.handle_timeout(Instant::now());
                }
            }
        }
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn iap2_bootstrap_runs_over_the_tunnel() {
    const SEED: i64 = 0x1234_5678_9ABC;
    let mut harness = start_receiver();
    let phone = PhoneIdentity::generate();
    let (mut client, handle) = pair(&mut harness, &phone).await;
    let shared = *client.shared_secret().expect("verified");
    let events = std::mem::replace(
        &mut harness.events,
        tokio::sync::mpsc::unbounded_channel().1,
    );
    let bridge = tokio::spawn(accessory_bridge(events, handle));

    let timing = TimingResponder::spawn(LOCALHOST).await.unwrap();
    let ports = client
        .setup_session(&phone, timing.port(), &["iAPChannel"])
        .await
        .unwrap();
    let events = EventClient::connect(SocketAddr::new(LOCALHOST, ports.event), &shared)
        .await
        .unwrap();
    client.record().await.unwrap();
    let port = client.setup_iap2_tunnel(SEED).await.unwrap();
    let mut tunnel = TunnelClient::connect(SocketAddr::new(LOCALHOST, port), &shared, SEED)
        .await
        .unwrap();
    let mut commands = events.forward();
    let summary = tunnel
        .run_device(
            &mut commands,
            carplay_iap2::device::DeviceConfig::default(),
            Duration::from_secs(20),
        )
        .await
        .unwrap();
    bridge.abort();

    assert!(summary.problems.is_empty(), "{:?}", summary.problems);
    assert_eq!(
        summary.authenticated,
        Some(true),
        "the device verifies the signature against the certificate"
    );
    assert!(summary.bootstrap_complete(), "{summary:?}");
    assert_eq!(
        summary.wifi.as_ref().map(|w| w.ssid.as_str()),
        Some("SimCar-0001")
    );
    assert!(summary.start_session.is_some());
    // The file transfer session (Now Playing artwork) is declared next to the control one,
    // and the metadata subscriptions go out before the access point.
    assert_eq!(
        summary.accessory_link_params,
        Some(carplay_iap2::link::SyncParams::zero_ack().with_file_transfer())
    );
    assert!(summary.now_playing_request.is_some(), "{summary:?}");
}

/// The events up to the `Ended` of the connection from `local`, which is to close.
async fn events_until_ended(harness: &mut Harness, local: SocketAddr) -> Vec<SessionEvent> {
    let mut seen = Vec::new();
    let mut session = None;
    tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            let event = harness.events.recv().await.expect("event channel closed");
            match &event {
                SessionEvent::Started {
                    session: id, peer, ..
                } if *peer == local => {
                    session = Some(*id);
                }
                SessionEvent::Ended { session: id, .. } if Some(*id) == session => return,
                _ => {}
            }
            seen.push(event);
        }
    })
    .await
    .expect("the connection ended");
    seen
}

/// Anyone who reaches the port may pair transiently with the fixed setup code (an AirPlay
/// sender does): the connection is encrypted, but its SETUP is refused (470), with a
/// microphone stream too, and the application hears of no pairing, phone or stream. The
/// phone a stored pairing verified sets up a session as before.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_transient_pairing_gets_no_session_and_no_microphone() {
    let mut harness = start_receiver();
    let timing = TimingResponder::spawn(LOCALHOST).await.unwrap();
    let phone = PhoneIdentity::generate();
    let mut stranger = ControlClient::connect(harness.control).await.unwrap();
    let local = stranger.local_addr().unwrap();
    stranger
        .pair_setup_transient()
        .await
        .expect("transient pair-setup");
    // Encrypted: /info is answered.
    stranger.info().await.expect("/info");
    for setup in [
        stranger
            .setup_session(&phone, timing.port(), &[])
            .await
            .err(),
        stranger
            .setup_session_with_microphone(AUDIO_STREAM_ID, PCM_16K_MONO, timing.port())
            .await
            .err(),
    ] {
        assert!(
            matches!(setup, Some(SimError::Status { status: 470, .. })),
            "{setup:?}"
        );
    }
    drop(stranger);
    let seen = events_until_ended(&mut harness, local).await;
    assert!(
        !seen.iter().any(|e| matches!(
            e,
            SessionEvent::Verified { .. }
                | SessionEvent::Phone { .. }
                | SessionEvent::AudioStarted { .. }
        )),
        "{seen:?}"
    );

    let (mut client, _handle) = pair(&mut harness, &phone).await;
    client
        .setup_session_with_microphone(AUDIO_STREAM_ID, PCM_16K_MONO, timing.port())
        .await
        .expect("the paired phone's SETUP");
    expect_event(
        &mut harness.events,
        "AudioStarted",
        |e| matches!(e, SessionEvent::AudioStarted { stream, .. } if stream.wants_microphone),
    )
    .await;
}

/// A phone the receiver has no pairing for may pair only while the pairing window is open:
/// before it opens, its pair-setup ends with Unavailable (6) in M6 and nothing is stored.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_new_phone_pairs_only_while_pairing_is_open() {
    let mut harness = start_receiver_closed();
    let phone = PhoneIdentity::generate();
    let mut client = ControlClient::connect(harness.control).await.unwrap();
    match client.pair_setup(&phone).await {
        Err(SimError::Protocol(message)) => {
            assert_eq!(message, ClientError::Accessory(6).to_string());
        }
        other => panic!("expected M6 with the Unavailable error, got {other:?}"),
    }
    assert_eq!(harness.store.list(), []);
    let accessory = harness.identity.public_key().to_bytes();
    assert!(client.pair_verify(&phone, accessory).await.is_err());

    harness.pairing.set_open(true);
    let (mut client, _handle) = pair(&mut harness, &phone).await;
    let timing = TimingResponder::spawn(LOCALHOST).await.unwrap();
    client
        .setup_session(&phone, timing.port(), &[])
        .await
        .expect("session SETUP");
    assert!(harness.store.get(phone.id.as_bytes()).is_some());
}

/// What the owner's iPhone did on the test laptop (2026-11-28, two connections 26 minutes
/// apart): on every connection a full pair-setup (method 0, not transient) under the same
/// controller identifier, then pair-verify, `/auth-setup` and SETUP. A phone that paired in
/// an earlier run does all of that while the pairing window is closed.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_paired_phone_connects_again_while_pairing_is_closed() {
    let mut harness = start_receiver_closed();
    let phone = PhoneIdentity::generate();
    harness
        .store
        .put(ControllerPairing {
            id: phone.id.clone().into_bytes(),
            public_key: phone.key.verifying_key().to_bytes(),
            admin: true,
        })
        .unwrap();
    let timing = TimingResponder::spawn(LOCALHOST).await.unwrap();
    for _ in 0..2 {
        let (mut client, _handle) = pair(&mut harness, &phone).await;
        let ports = client
            .setup_session(&phone, timing.port(), &[])
            .await
            .expect("session SETUP");
        let shared = *client.shared_secret().expect("verified");
        let _events = EventClient::connect(SocketAddr::new(LOCALHOST, ports.event), &shared)
            .await
            .expect("event channel");
        expect_event(&mut harness.events, "Phone", |e| {
            matches!(e, SessionEvent::Phone { .. })
        })
        .await;
        client.record().await.expect("RECORD");
        drop(client);
        expect_event(&mut harness.events, "Ended", |e| {
            matches!(e, SessionEvent::Ended { .. })
        })
        .await;
    }
    assert_eq!(harness.store.list().len(), 1);
}
