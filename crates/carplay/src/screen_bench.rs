//! A benchmark of the CarPlay picture's path, end to end: a simulated phone streams an
//! H.264 clip (Annex-B) over an encrypted screen stream to a receiver on localhost (and
//! sends `POST /feedback` every second, as an iPhone does), [`Media`]
//! routes it as the app does, and `run_ui` decodes and shows it. Ignored by default; run it
//! in a desktop session (or under Xvfb) with a clip:
//!
//! ```sh
//! ffmpeg -f lavfi -i testsrc2=size=1280x720:rate=60 -t 20 -b:v 8M -c:v libx264 \
//!     -profile:v main -x264-params keyint=infinite:scenecut=0:bframes=0 \
//!     -bsf:v h264_mp4toannexb -f h264 clip.h264
//! CARPLAY_BENCH_CLIP=clip.h264 CARPLAY_BENCH_FPS=60 \
//!     cargo test --release -p carplay screen_bench -- --ignored --nocapture
//! ```
//!
//! The clip's key frame goes first, then a pause (`CARPLAY_BENCH_PAUSE_MS`, default 1000)
//! while the decoder and the window set up; the rest follow at the rate.
//! `CARPLAY_BENCH_FRAMES` limits the frames sent (default: the whole clip), and
//! `CARPLAY_BENCH_WINDOW=WxH` opens a smaller window (default: the clip's size), which keeps
//! a software renderer's drawing (Mesa's llvmpipe under Xvfb) from swamping the rest.
//!
//! It prints, for the time the clip plays, each thread's CPU time and voluntary context
//! switches (its wakeups) per frame after the key frame, from `/proc/self/task`. For
//! instruction counts, run it under `valgrind --tool=callgrind --separate-threads=yes` with
//! two frame counts, a long pause (the window compiles its shaders under valgrind) and a rate
//! slow enough for every picture to be shown (1 fps): the difference of a thread's totals,
//! divided by the difference in frames, is its cost per frame.

use std::collections::BTreeMap;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::sync::Arc;
use std::sync::mpsc as std_mpsc;
use std::time::Duration;

use carplay_airplay::{Receiver, ReceiverServices};
use carplay_media::{UiCommand, UiConfig, h264};
use carplay_sim::{ControlClient, EventClient, PhoneIdentity, ScreenSender, TimingResponder};
use tokio::sync::{mpsc, oneshot};

use crate::media::Media;

const LOCALHOST: IpAddr = IpAddr::V4(Ipv4Addr::LOCALHOST);
const DISPLAY_UUID: &str = "e5f7a68d-7b0f-4305-984b-974f677a150b";

/// CPU time (ns) and voluntary and involuntary context switches of each thread, summed by
/// thread name.
fn thread_stats() -> BTreeMap<String, (u64, u64, u64)> {
    let mut stats = BTreeMap::new();
    let Ok(tasks) = std::fs::read_dir("/proc/self/task") else {
        return stats;
    };
    for task in tasks.flatten() {
        let path = task.path();
        let name = std::fs::read_to_string(path.join("comm")).unwrap_or_default();
        // schedstat: time on the CPU (ns), time waiting to run, timeslices.
        let cpu = std::fs::read_to_string(path.join("schedstat"))
            .ok()
            .and_then(|s| s.split_whitespace().next()?.parse().ok())
            .unwrap_or(0);
        let status = std::fs::read_to_string(path.join("status")).unwrap_or_default();
        let field = |key: &str| {
            status
                .lines()
                .find_map(|line| line.strip_prefix(key))
                .and_then(|v| v.trim().parse().ok())
                .unwrap_or(0)
        };
        let entry = stats
            .entry(name.trim().to_owned())
            .or_insert((0u64, 0u64, 0u64));
        entry.0 += cpu;
        entry.1 += field("voluntary_ctxt_switches:");
        entry.2 += field("nonvoluntary_ctxt_switches:");
    }
    stats
}

fn services(width: u32, height: u32) -> ReceiverServices {
    use carplay_airplay::info::{DisplayInfo, InputMode, ReceiverInfo, SOURCE_VERSION};
    use carplay_hap::{AccessoryIdentity, MemoryPairingStore};

    let identity = Arc::new(AccessoryIdentity::new(
        "2B9A4C7E-1F3D-4E5A-8B6C-0D1E2F3A4B5C",
        [7u8; 32],
    ));
    let info = ReceiverInfo {
        device_id: "02:00:00:00:00:01".parse().unwrap(),
        pairing_id: identity.pairing_id().to_owned(),
        public_key: identity.public_key().to_bytes(),
        name: "Bench Car".into(),
        model: "CarPlay".into(),
        manufacturer: "Test".into(),
        source_version: SOURCE_VERSION.into(),
        firmware_revision: "0.0.0".into(),
        bluetooth_address: None,
        display: DisplayInfo {
            uuid: DISPLAY_UUID.into(),
            width_pixels: u16::try_from(width).unwrap(),
            height_pixels: u16::try_from(height).unwrap(),
            width_mm: 154,
            height_mm: 92,
            max_fps: 60,
            input: InputMode::Touch,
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
        // The bench's phone pairs for the first time.
        pairing: carplay_airplay::PairingWindow::new(true),
    }
}

/// Microseconds as NTP 32.32 (the screen stream's timestamps).
fn ntp(micros: u64) -> u64 {
    ((micros / 1_000_000) << 32) | (((micros % 1_000_000) << 32) / 1_000_000)
}

/// Pairs, sets up a session and the screen, then streams `frames` at `fps`; returns the
/// thread statistics from the first frame to shortly after the last.
#[allow(clippy::type_complexity)]
async fn phone(
    control: SocketAddr,
    config: Vec<u8>,
    frames: Vec<Vec<u8>>,
    fps: u32,
    pause: Duration,
    (width, height): (u32, u32),
) -> (
    BTreeMap<String, (u64, u64, u64)>,
    BTreeMap<String, (u64, u64, u64)>,
) {
    let phone = PhoneIdentity::generate();
    let mut client = ControlClient::connect(control).await.unwrap();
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
    // Touches come back as HID reports; take them as the phone would.
    let commands = tokio::spawn(async move { while events.next_command().await.is_ok() {} });
    let screen_id = 0x5ce5_0002;
    let port = client.setup_screen(screen_id, DISPLAY_UUID).await.unwrap();
    let mut screen = ScreenSender::connect(SocketAddr::new(LOCALHOST, port), &shared, screen_id)
        .await
        .unwrap();
    #[allow(clippy::cast_precision_loss)]
    screen
        .send_config(&config, width as f32, height as f32)
        .await
        .unwrap();
    client.record().await.unwrap();
    // `POST /feedback` every second, as an iPhone sends it (it also keeps the session's
    // watchdog from ending it during the pause).
    let feedback = tokio::spawn(async move {
        let mut tick = tokio::time::interval(Duration::from_secs(1));
        loop {
            tick.tick().await;
            if client.feedback().await.is_err() {
                break;
            }
        }
    });
    // The key frame first; then the decoder, the window and its video texture are ready.
    let (key_frame, frames) = frames.split_first().unwrap();
    screen.send_frame(key_frame, 0).await.unwrap();
    tokio::time::sleep(pause).await;

    let before = thread_stats();
    let period = Duration::from_secs(1) / fps;
    let start = tokio::time::Instant::now();
    for (n, frame) in (1..).zip(frames) {
        let at = period * n;
        tokio::time::sleep_until(start + at).await;
        let micros = u64::try_from(at.as_micros()).unwrap();
        screen.send_frame(frame, ntp(micros)).await.unwrap();
    }
    // The last frames reach the window.
    tokio::time::sleep(Duration::from_millis(200)).await;
    let after = thread_stats();
    commands.abort();
    feedback.abort();
    (before, after)
}

#[test]
#[ignore = "a benchmark: needs a clip (CARPLAY_BENCH_CLIP) and a display"]
fn screen_bench() {
    let Some(clip) = std::env::var_os("CARPLAY_BENCH_CLIP") else {
        println!("screen_bench: set CARPLAY_BENCH_CLIP to an Annex-B H.264 clip");
        return;
    };
    let number = |name: &str, default: usize| {
        std::env::var(name)
            .ok()
            .and_then(|v| v.parse().ok())
            .unwrap_or(default)
    };
    let fps = u32::try_from(number("CARPLAY_BENCH_FPS", 60)).unwrap();
    let _ = tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("info")),
        )
        .try_init();

    let data = std::fs::read(clip).unwrap();
    let stream = h264::annexb_to_avcc(&data).unwrap();
    let mut frames = stream.access_units;
    frames.truncate(number("CARPLAY_BENCH_FRAMES", frames.len()));
    let mut decoder =
        carplay_media::VideoDecoder::new(carplay_media::VideoCodec::H264, &stream.config).unwrap();
    let (width, height) = frames
        .iter()
        .find_map(|f| {
            decoder
                .decode(f)
                .ok()
                .flatten()
                .map(|p| (p.width, p.height))
        })
        .unwrap();
    drop(decoder);
    let bytes: usize = frames.iter().map(Vec::len).sum();
    println!(
        "screen_bench: {width}x{height}, {} frames ({bytes} bytes) at {fps} fps",
        frames.len()
    );

    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .thread_name("carplay")
        .build()
        .unwrap();
    let (ui_tx, ui_rx) = std_mpsc::channel();
    let (ui_events_tx, mut ui_events) = mpsc::unbounded_channel();
    let (done_tx, done) = oneshot::channel();
    let quit = ui_tx.clone();
    // Statistics cover the frames after the key frame.
    let count = frames.len().saturating_sub(1).max(1);
    let pause = Duration::from_millis(number("CARPLAY_BENCH_PAUSE_MS", 1000).try_into().unwrap());
    runtime.spawn(async move {
        let (receiver, mut session_events) = Receiver::bind(services(width, height), 0).unwrap();
        let control = SocketAddr::new(LOCALHOST, receiver.local_addr().unwrap().port());
        tokio::spawn(receiver.serve());
        let phone = tokio::spawn(phone(
            control,
            stream.config,
            frames,
            fps,
            pause,
            (width, height),
        ));
        // The app's loop, reduced to the picture and the touches.
        let mut media = Media::new(Some(ui_tx), false, false);
        let mut phone = std::pin::pin!(phone);
        let stats = loop {
            tokio::select! {
                Some(event) = session_events.recv() => media.on_session_event(&event),
                Some(event) = ui_events.recv() => media.on_ui_event(&event),
                stats = &mut phone => break stats.unwrap(),
            }
        };
        let _ = quit.send(UiCommand::Quit);
        let _ = done_tx.send(stats);
        // Keep `media` (and the session) until the window has closed.
        while let Some(event) = session_events.recv().await {
            media.on_session_event(&event);
        }
    });

    // The window's CarPlay size; the picture is scaled into it.
    let window = std::env::var("CARPLAY_BENCH_WINDOW").ok().and_then(|size| {
        let (w, h) = size.split_once('x')?;
        Some((w.parse().ok()?, h.parse().ok()?))
    });
    let (window_width, window_height) = window.unwrap_or((width, height));
    let cfg = UiConfig {
        width: window_width,
        height: window_height,
        title: "screen_bench".to_owned(),
        ..UiConfig::default()
    };
    carplay_media::run_ui(cfg, ui_rx, ui_events_tx).unwrap();
    let (before, after) = runtime.block_on(done).unwrap();
    runtime.shutdown_timeout(Duration::from_secs(1));

    let per_frame = |value: u64| {
        #[allow(clippy::cast_precision_loss)]
        let value = value as f64 / count as f64;
        value
    };
    println!("thread                  CPU us/frame  wakeups/frame  preempted/frame");
    let mut total = (0, 0, 0);
    for (name, (cpu, voluntary, involuntary)) in &after {
        let (cpu0, voluntary0, involuntary0) = before.get(name).copied().unwrap_or_default();
        let delta = (
            cpu.saturating_sub(cpu0),
            voluntary.saturating_sub(voluntary0),
            involuntary.saturating_sub(involuntary0),
        );
        if delta == (0, 0, 0) {
            continue;
        }
        total = (total.0 + delta.0, total.1 + delta.1, total.2 + delta.2);
        println!(
            "{name:<22} {:>12.1} {:>14.2} {:>16.2}",
            per_frame(delta.0) / 1000.0,
            per_frame(delta.1),
            per_frame(delta.2)
        );
    }
    println!(
        "{:<22} {:>12.1} {:>14.2} {:>16.2}",
        "total",
        per_frame(total.0) / 1000.0,
        per_frame(total.1),
        per_frame(total.2)
    );
}
