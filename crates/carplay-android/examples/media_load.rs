//! A load for the Android media path, in one process on the host, for profiling: a receiver
//! (`Receiver::start_with`, the testing identity) and a simulated iPhone that streams the
//! screen (a key frame, then P frames, at a steady rate) and AAC-LC music (48 kHz stereo,
//! 1024 samples per packet), both sealed as an iPhone seals them.
//!
//! The sink stands in for the app and moves the data as `bridge.rs` and the app do, without a
//! JVM: per video frame, the dispatch thread's copy into a new zeroed array (`NewByteArray` and
//! `SetByteArrayRegion`), the hand-off to the decoder thread, and its copy into a reused input
//! buffer (`ByteBuffer.put` into `MediaCodec`); per audio packet, the same copies, then the
//! stream thread's `playoutAdmit` and, with 4 KB of decoded PCM, `playoutPacket` (its copy of the
//! PCM into Rust, then the real [`Playouts`]).
//!
//! ```sh
//! cargo run --release -p carplay-android --example media_load -- --seconds 10 --fps 60 --p-kb 40
//! valgrind --tool=callgrind target/release/examples/media_load --seconds 10 --fps 30
//! ```
//!
//! Options: `--seconds N` (10), `--fps N` (60), `--key-kb N` (200, the first frame), `--p-kb N`
//! (40, every other frame), `--no-audio`, `--no-video`. It prints what reached the "decoders",
//! what was dropped, and the time from the phone's send to the decoder thread.

use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::sync::mpsc::{self, Receiver as StdReceiver};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use carplay_android::bridge::{VideoReceiver, VideoSender, video_queue};
use carplay_android::config::Config;
use carplay_android::output::{Event, Output, Sink};
use carplay_android::playout::Playouts;
use carplay_android::runtime::Receiver;
use carplay_media::playout::PlayoutAction;
use carplay_sim::{
    AudioSender, ControlClient, EventClient, PhoneIdentity, ScreenSender, TimingResponder,
};
use plist::Value;

type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;

/// Bit 23: AAC-LC 48 kHz stereo.
const AAC_LC: u64 = 1 << 23;
/// AAC-LC at about 128 kbit/s: 1024 samples at 48 kHz in about 340 bytes; 400 with headroom.
const AAC_PACKET: usize = 400;
/// One decoded AAC packet: 1024 frames of 16-bit stereo.
const PCM_PACKET: usize = 4096;
/// An `avcC` record with one SPS and one PPS (the simulated phone's).
const AVCC: [u8; 19] = [
    1, 0x64, 0, 0x1f, 0xff, 0xe1, 0, 4, 0x67, 0x64, 0, 0x1f, 1, 0, 4, 0x68, 0xee, 0x3c, 0x80,
];

struct Options {
    seconds: u64,
    fps: u64,
    key_kb: usize,
    p_kb: usize,
    audio: bool,
    video: bool,
}

impl Options {
    fn parse() -> Result<Self> {
        let args: Vec<String> = std::env::args().skip(1).collect();
        let value = |name: &str, default: u64| -> Result<u64> {
            match args.iter().position(|a| a == name) {
                Some(i) => Ok(args.get(i + 1).ok_or("missing value")?.parse()?),
                None => Ok(default),
            }
        };
        Ok(Self {
            seconds: value("--seconds", 10)?,
            fps: value("--fps", 60)?.max(1),
            key_kb: usize::try_from(value("--key-kb", 200)?)?,
            p_kb: usize::try_from(value("--p-kb", 40)?)?,
            audio: !args.iter().any(|a| a == "--no-audio"),
            video: !args.iter().any(|a| a == "--no-video"),
        })
    }
}

/// What the stand-in app saw.
#[derive(Debug, Default)]
struct Stats {
    frames: u64,
    frame_bytes: u64,
    /// Frames the sink refused (a full queue).
    frames_dropped: u64,
    /// Send-to-decoder time of each frame, in microseconds.
    latencies_us: Vec<u64>,
    packets: u64,
    pcm_written: u64,
}

/// The app's side of `bridge.rs` `JniSink`: the same routing and queues.
struct AppSink {
    video: VideoSender,
    audio: mpsc::Sender<Output>,
}

impl Sink for AppSink {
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
            _ => true,
        }
    }
}

/// A Java `byte[]` made from Rust bytes: a new zeroed array, then the copy.
fn java_array(data: &[u8]) -> Vec<u8> {
    let mut array = vec![0u8; data.len()];
    array.copy_from_slice(data);
    array
}

/// The dispatch thread for video, then the decoder thread with its input buffer.
fn video_app(outputs: &VideoReceiver, stats: &Mutex<Stats>, start: Instant) {
    let (decoder, frames) = mpsc::channel::<(Vec<u8>, i64)>();
    let thread = std::thread::spawn(move || {
        let mut input = vec![0u8; 1 << 20];
        let mut seen = Vec::new();
        while let Ok((data, pts_us)) = frames.recv() {
            let size = data.len().min(input.len());
            input[..size].copy_from_slice(&data[..size]);
            std::hint::black_box(&input);
            let now = u64::try_from(start.elapsed().as_micros()).unwrap_or(u64::MAX);
            seen.push((size, now.saturating_sub(pts_us.unsigned_abs())));
        }
        seen
    });
    while let Some(output) = outputs.recv() {
        if let Output::VideoFrame { data, pts_us } = output {
            let _ = decoder.send((java_array(&data), pts_us));
        }
    }
    drop(decoder);
    let seen = thread.join().unwrap_or_default();
    let mut stats = stats.lock().unwrap_or_else(PoisonError::into_inner);
    for (size, latency) in seen {
        stats.frames += 1;
        stats.frame_bytes += u64::try_from(size).unwrap_or(0);
        stats.latencies_us.push(latency);
    }
}

/// The dispatch thread for audio, then a thread per stream with its decoder and playout.
fn audio_app(outputs: &StdReceiver<Output>, stats: &Mutex<Stats>, playouts: &Arc<Playouts>) {
    let mut stream: Option<mpsc::Sender<(Vec<u8>, u32)>> = None;
    let mut threads = Vec::new();
    while let Ok(output) = outputs.recv() {
        match output {
            Output::AudioOpen(open) => {
                let ms = |value: u32| Duration::from_millis(u64::from(value));
                let range = carplay_media::PlayoutRange::new(
                    ms(open.cushion_min_ms),
                    ms(open.cushion_max_ms),
                );
                let handle = playouts.open(open.stream, &open.audio_type, range, open.clock_rate);
                playouts.device(handle, Duration::from_millis(20));
                let (tx, rx) = mpsc::channel();
                stream = Some(tx);
                let playouts = playouts.clone();
                threads.push(std::thread::spawn(move || {
                    stream_thread(&rx, &playouts, handle, open.channels, open.sample_rate)
                }));
            }
            Output::Audio {
                data, timestamp, ..
            } => {
                if let Some(stream) = &stream {
                    let _ = stream.send((java_array(&data), timestamp));
                }
            }
            _ => {}
        }
    }
    drop(stream);
    for thread in threads {
        let (packets, written) = thread.join().unwrap_or_default();
        let mut stats = stats.lock().unwrap_or_else(PoisonError::into_inner);
        stats.packets += packets;
        stats.pcm_written += written;
    }
}

/// `Audio.kt` `runDecoder` for one stream: admit, decoder input, 4 KB of PCM out, playout.
fn stream_thread(
    packets: &StdReceiver<(Vec<u8>, u32)>,
    playouts: &Playouts,
    handle: u64,
    channels: u8,
    rate: u32,
) -> (u64, u64) {
    let mut input = vec![0u8; 8192];
    // A quiet tone, so the playout's silence check reads every sample.
    let pcm: Vec<u8> = (0..PCM_PACKET / 2)
        .flat_map(|i| i16::try_from(i % 64 * 200).unwrap_or(0).to_le_bytes())
        .collect();
    // The track plays in real time: what was written plays out until `heard_until`.
    let mut heard_until = Instant::now();
    let packet = carplay_android::playout::pcm16_duration(PCM_PACKET, u32::from(channels), rate);
    let (mut count, mut written) = (0, 0);
    while let Ok((data, timestamp)) = packets.recv() {
        count += 1;
        if !playouts.admit(handle, timestamp) {
            continue;
        }
        let size = data.len().min(input.len());
        input[..size].copy_from_slice(&data[..size]);
        std::hint::black_box(&input);
        // `playoutPacket`: the PCM array copied into Rust, then the decision.
        let copy = java_array(&pcm);
        let now = Instant::now();
        let queued = heard_until.saturating_duration_since(now);
        let action = playouts.packet(
            handle,
            now,
            timestamp,
            queued,
            &copy,
            u32::from(channels),
            rate,
        );
        let added = match action {
            PlayoutAction::Drop => continue,
            PlayoutAction::Queue => packet,
            PlayoutAction::QueueAfterSilence(silence) => silence + packet,
        };
        heard_until = heard_until.max(now) + added;
        written += 1;
    }
    (count, written)
}

fn main() -> Result<()> {
    let options = Options::parse()?;
    let dir = std::env::temp_dir().join(format!("carplay-media-load-{}", std::process::id()));
    std::fs::create_dir_all(&dir)?;
    let config = Config::from_json(
        r#"{"name": "Load Car", "port": 0,
            "display": {"widthPixels": 1280, "heightPixels": 720, "xdpi": 160, "ydpi": 160}}"#,
    )?;
    let (video_tx, video_rx) = video_queue();
    let (audio_tx, audio_rx) = mpsc::channel();
    let sink: Arc<dyn Sink> = Arc::new(AppSink {
        video: video_tx,
        audio: audio_tx,
    });
    let stats = Arc::new(Mutex::new(Stats::default()));
    let playouts = Arc::new(Playouts::default());
    let start = Instant::now();
    let video_thread = {
        let stats = stats.clone();
        std::thread::spawn(move || video_app(&video_rx, &stats, start))
    };
    let audio_thread = {
        let stats = stats.clone();
        let playouts = playouts.clone();
        std::thread::spawn(move || audio_app(&audio_rx, &stats, &playouts))
    };
    let coprocessor = Arc::new(carplay_mfi::testing::coprocessor());
    let receiver = Receiver::start_with(&config, &dir, sink, coprocessor)?;
    playouts.set_clock(Some(receiver.playback_clock()));
    let target = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), receiver.port());

    let runtime = tokio::runtime::Runtime::new()?;
    let sent = runtime.block_on(phone(target, &options, start))?;
    // Let the queues empty.
    std::thread::sleep(Duration::from_millis(500));
    playouts.set_clock(None);
    receiver.stop();
    let _ = video_thread.join();
    let _ = audio_thread.join();
    let _ = std::fs::remove_dir_all(&dir);

    let mut stats = stats.lock().unwrap_or_else(PoisonError::into_inner);
    stats.frames_dropped = sent.0.saturating_sub(stats.frames);
    stats.latencies_us.sort_unstable();
    let percentile = |p: usize| {
        stats
            .latencies_us
            .get(stats.latencies_us.len().saturating_sub(1) * p / 100)
            .copied()
            .unwrap_or(0)
    };
    println!(
        "video: {} of {} frames ({} MB), {} not delivered; send to decoder p50 {} us, p90 {} us, p99 {} us",
        stats.frames,
        sent.0,
        stats.frame_bytes / 1_000_000,
        stats.frames_dropped,
        percentile(50),
        percentile(90),
        percentile(99),
    );
    println!(
        "audio: {} of {} packets, {} written",
        stats.packets, sent.1, stats.pcm_written
    );
    Ok(())
}

/// The simulated iPhone: pairs, sets up the session, the screen and a media stream, then
/// streams both for the given time. Returns the frames and packets sent.
async fn phone(target: SocketAddr, options: &Options, start: Instant) -> Result<(u64, u64)> {
    let phone = PhoneIdentity::generate();
    let mut client = ControlClient::connect(target).await?;
    let local = client.local_addr()?;
    let accessory = client.pair_setup(&phone).await?;
    client.pair_verify(&phone, accessory.public_key).await?;
    let shared = *client.shared_secret().ok_or("no shared secret")?;
    let timing = TimingResponder::spawn(local.ip()).await?;
    let ports = client.setup_session(&phone, timing.port(), &[]).await?;
    let mut events =
        EventClient::connect(SocketAddr::new(target.ip(), ports.event), &shared).await?;
    let commands = tokio::spawn(async move { while events.next_command().await.is_ok() {} });
    let info = client.info().await?;
    let uuid = info
        .get("displays")
        .and_then(Value::as_array)
        .and_then(|d| d.first())
        .and_then(Value::as_dictionary)
        .and_then(|d| d.get("uuid"))
        .and_then(Value::as_string)
        .unwrap_or_default()
        .to_owned();
    let screen_id = 0x5ce5_0002;
    let port = client.setup_screen(screen_id, &uuid).await?;
    let mut screen =
        ScreenSender::connect(SocketAddr::new(target.ip(), port), &shared, screen_id).await?;
    screen.send_config(&AVCC, 1280.0, 720.0).await?;
    let audio_id = 0x4000;
    let (data_port, _) = client.setup_audio(102, "media", audio_id, AAC_LC).await?;
    let mut audio = AudioSender::new(
        SocketAddr::new(target.ip(), data_port),
        &shared,
        audio_id,
        102,
    )
    .await?;
    client.record().await?;

    let key = frame(0x65, options.key_kb * 1024);
    let p = frame(0x41, options.p_kb * 1024);
    let aac = noise(AAC_PACKET, 7);
    // A fixed count, so runs under a profiler (which may fall behind the clock) compare.
    let frames = if options.video {
        options.fps * options.seconds
    } else {
        0
    };
    let packets = if options.audio {
        options.seconds * 48_000 / 1024
    } else {
        0
    };
    let video = async {
        let period = Duration::from_micros(1_000_000 / options.fps);
        let begin = tokio::time::Instant::now();
        let mut sent = 0u64;
        while sent < frames {
            let data = if sent == 0 { &key } else { &p };
            // The timestamp is the send time, so the decoder side can tell the delay.
            let micros = u64::try_from(start.elapsed().as_micros()).unwrap_or(0);
            screen.send_frame(data, ntp(micros)).await?;
            sent += 1;
            tokio::time::sleep_until(begin + period * u32::try_from(sent)?).await;
        }
        Ok::<_, Box<dyn std::error::Error>>(sent)
    };
    let music = async {
        let period = Duration::from_secs_f64(1024.0 / 48_000.0);
        let begin = tokio::time::Instant::now();
        let mut sent = 0u32;
        while u64::from(sent) < packets {
            audio.send(sent.wrapping_mul(1024), &aac).await?;
            sent += 1;
            tokio::time::sleep_until(begin + period * sent).await;
        }
        Ok::<_, Box<dyn std::error::Error>>(u64::from(sent))
    };
    let (frames, packets) = tokio::try_join!(video, music)?;
    tokio::time::sleep(Duration::from_millis(300)).await;
    client.teardown(None).await?;
    commands.abort();
    Ok((frames, packets))
}

/// One access unit: a single NAL unit of the given type and size behind a 4-byte length.
fn frame(header: u8, size: usize) -> Vec<u8> {
    let size = size.max(8);
    let mut nal = noise(size - 4, u64::from(header));
    nal[0] = header;
    let mut out = u32::try_from(nal.len()).unwrap_or(0).to_be_bytes().to_vec();
    out.extend_from_slice(&nal);
    out
}

/// Bytes that do not compress (slice data looks like this).
fn noise(size: usize, seed: u64) -> Vec<u8> {
    let mut state = seed | 1;
    (0..size)
        .map(|_| {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            state.to_le_bytes()[0]
        })
        .collect()
}

/// Microseconds as NTP 32.32.
fn ntp(micros: u64) -> u64 {
    let seconds = micros / 1_000_000;
    let fraction = ((micros % 1_000_000) << 32) / 1_000_000;
    (seconds << 32) | fraction
}
