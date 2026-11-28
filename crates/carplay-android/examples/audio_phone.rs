//! A simulated iPhone that plays a real audio clip to a running receiver over a link with
//! Wi-Fi-like jitter, to check the app's adaptive playout in an emulator: the cushion should
//! grow when packets come late and the stream keep playing.
//!
//! ```sh
//! # Music: AAC-LC 48 kHz stereo (ADTS), as an iPhone sends media.
//! ffmpeg -f lavfi -i sine=frequency=440:sample_rate=48000 -ac 2 -t 60 -c:a aac -b:a 128k tone.aac
//! # A call: Opus 48 kHz mono in 20 ms packets.
//! ffmpeg -f lavfi -i sine=frequency=440:sample_rate=48000 -ac 1 -t 60 -c:a libopus \
//!     -b:a 48k -frame_duration 20 tone.opus
//! cargo ndk -t arm64-v8a -P 29 build -p carplay-android --example audio_phone --release
//! adb push tone.aac target/aarch64-linux-android/release/examples/audio_phone /data/local/tmp/
//! adb shell /data/local/tmp/audio_phone 127.0.0.1:7000 /data/local/tmp/tone.aac 40
//! ```
//!
//! It pairs, sets up a session and one audio stream (`media` for AAC, `telephony` for Opus),
//! then sends the clip in real time for the given number of seconds: the first 8 s on a clean
//! link, then with jitter (every 300 to 700 ms the link holds packets for 60 to 250 ms and then
//! delivers them at once, as Wi-Fi power save does, and about 1 in 100 packets is lost), and
//! the last 8 s clean again. The receiver logs the cushion as it moves (with the app's detailed
//! log on) and a summary when the stream closes.

use std::net::SocketAddr;
use std::process::ExitCode;
use std::time::{Duration, Instant};

use carplay_airplay::rtsp::{CONTENT_TYPE_PLIST, Request};
use carplay_sim::{AudioSender, ControlClient, EventClient, PhoneIdentity, TimingResponder};
use plist::{Dictionary, Value};

type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;

/// Clean link at the start and at the end.
const CLEAN: Duration = Duration::from_secs(8);

#[tokio::main]
async fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().collect();
    let (Some(target), Some(clip)) = (
        args.get(1).and_then(|a| a.parse::<SocketAddr>().ok()),
        args.get(2),
    ) else {
        eprintln!("usage: audio_phone <receiver-address:port> <clip.aac|clip.opus> [seconds]");
        return ExitCode::FAILURE;
    };
    let seconds = args.get(3).and_then(|s| s.parse().ok()).unwrap_or(40);
    match run(target, clip, seconds).await {
        Ok(()) => ExitCode::SUCCESS,
        Err(err) => {
            println!("FAIL  {err}");
            ExitCode::FAILURE
        }
    }
}

/// A clip as the phone sends it: packets, the RTP ticks each one spans, and the stream it
/// belongs in.
struct Clip {
    packets: Vec<Vec<u8>>,
    step: u32,
    clock_rate: u32,
    audio_type: &'static str,
    stream_type: i64,
    format_bit: u32,
    latency_ms: i64,
}

/// Raw AAC frames from ADTS (1024 samples each).
fn adts_frames(data: &[u8]) -> Result<Vec<Vec<u8>>> {
    let mut frames = Vec::new();
    let mut at = 0;
    while at + 7 <= data.len() {
        let h = &data[at..at + 7];
        if h[0] != 0xFF || h[1] & 0xF0 != 0xF0 {
            return Err(format!("no ADTS sync at byte {at}").into());
        }
        let header = if h[1] & 1 == 1 { 7 } else { 9 };
        let length =
            (usize::from(h[3] & 3) << 11) | (usize::from(h[4]) << 3) | usize::from(h[5] >> 5);
        if length < header || at + length > data.len() {
            break;
        }
        frames.push(data[at + header..at + length].to_vec());
        at += length;
    }
    Ok(frames)
}

/// Opus packets from an Ogg file, without the two header packets.
fn ogg_packets(data: &[u8]) -> Result<Vec<Vec<u8>>> {
    let mut packets = Vec::new();
    let mut current = Vec::new();
    let mut at = 0;
    while at + 27 <= data.len() {
        if &data[at..at + 4] != b"OggS" {
            return Err(format!("no Ogg page at byte {at}").into());
        }
        let segments = usize::from(data[at + 26]);
        let table = data
            .get(at + 27..at + 27 + segments)
            .ok_or("truncated Ogg page")?;
        let mut body = at + 27 + segments;
        for &lacing in table {
            let end = body + usize::from(lacing);
            current.extend_from_slice(data.get(body..end).ok_or("truncated Ogg page")?);
            body = end;
            if lacing < 255 {
                packets.push(std::mem::take(&mut current));
            }
        }
        at = body;
    }
    Ok(packets.into_iter().skip(2).collect())
}

fn load(path: &str) -> Result<Clip> {
    let data = std::fs::read(path)?;
    let opus = std::path::Path::new(path)
        .extension()
        .is_some_and(|e| e.eq_ignore_ascii_case("opus"));
    if opus {
        Ok(Clip {
            packets: ogg_packets(&data)?,
            step: 960,
            clock_rate: 48_000,
            audio_type: "telephony",
            stream_type: 100,
            format_bit: 30,
            latency_ms: 80,
        })
    } else {
        Ok(Clip {
            packets: adts_frames(&data)?,
            step: 1024,
            clock_rate: 48_000,
            audio_type: "media",
            stream_type: 102,
            format_bit: 23,
            latency_ms: 1000,
        })
    }
}

/// A small deterministic generator, so runs are comparable.
struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }

    fn between(&mut self, low: u64, high: u64) -> u64 {
        low + self.next() % (high - low + 1)
    }
}

async fn run(target: SocketAddr, path: &str, seconds: u64) -> Result<()> {
    let clip = load(path)?;
    if clip.packets.is_empty() {
        return Err("the clip has no packets".into());
    }
    let phone = PhoneIdentity::generate();
    let mut client = ControlClient::connect(target).await?;
    let local = client.local_addr()?;
    let accessory = client.pair_setup(&phone).await?;
    client.pair_verify(&phone, accessory.public_key).await?;
    let shared = *client.shared_secret().ok_or("no shared secret")?;
    let timing = TimingResponder::spawn(local.ip()).await?;
    let ports = client
        .setup_session(&phone, timing.port(), &["viewAreas"])
        .await?;
    let mut events =
        EventClient::connect(SocketAddr::new(target.ip(), ports.event), &shared).await?;
    let commands = tokio::spawn(async move { while events.next_command().await.is_ok() {} });
    client.record().await?;

    let connection_id = 0x4000i64;
    let mut stream = Dictionary::new();
    stream.insert("type".into(), Value::Integer(clip.stream_type.into()));
    stream.insert("audioType".into(), clip.audio_type.into());
    stream.insert(
        "streamConnectionID".into(),
        Value::Integer(connection_id.into()),
    );
    stream.insert(
        "audioFormat".into(),
        Value::Integer((1u64 << clip.format_bit).into()),
    );
    stream.insert(
        "audioLatencyMs".into(),
        Value::Integer(clip.latency_ms.into()),
    );
    let mut body = Dictionary::new();
    body.insert(
        "streams".into(),
        Value::Array(vec![Value::Dictionary(stream)]),
    );
    let mut bytes = Vec::new();
    plist::to_writer_binary(&mut bytes, &Value::Dictionary(body))?;
    let request = Request::new("SETUP", &format!("rtsp://{target}/1234567"), "RTSP/1.0")
        .with_body(CONTENT_TYPE_PLIST, bytes);
    let response = client.request(request).await?;
    if response.status != 200 {
        return Err(format!("audio SETUP answered {}", response.status).into());
    }
    let data_port = plist::from_bytes::<Value>(&response.body)
        .ok()
        .and_then(|v| {
            v.as_dictionary()?
                .get("streams")?
                .as_array()?
                .first()?
                .as_dictionary()?
                .get("dataPort")?
                .as_signed_integer()
        })
        .and_then(|p| u16::try_from(p).ok())
        .ok_or("SETUP response lacks dataPort")?;
    let stream_type = u8::try_from(clip.stream_type)?;
    let mut sender = AudioSender::new(
        SocketAddr::new(target.ip(), data_port),
        &shared,
        connection_id,
        stream_type,
    )
    .await?;

    let packet_time = Duration::from_secs_f64(f64::from(clip.step) / f64::from(clip.clock_rate));
    let total = Duration::from_secs(seconds);
    let mut rng = Rng(0x9E37_79B9_7F4A_7C15);
    let start = Instant::now();
    let mut held_until = start;
    let mut next_stall = start + CLEAN;
    let (mut sent, mut lost, mut stalls) = (0u32, 0u32, 0u32);
    let mut worst = Duration::ZERO;
    let mut i = 0usize;
    loop {
        let due = start + packet_time * u32::try_from(i)?;
        if due.duration_since(start) >= total {
            break;
        }
        let jittery =
            due.duration_since(start) >= CLEAN && due.duration_since(start) + CLEAN < total;
        if jittery && due >= next_stall {
            // Power save: hold everything for a while, then deliver it in a burst.
            held_until = due + Duration::from_millis(rng.between(60, 250));
            next_stall = held_until + Duration::from_millis(rng.between(300, 700));
            stalls += 1;
        }
        let deliver = due.max(held_until);
        worst = worst.max(deliver.duration_since(due));
        tokio::time::sleep_until(deliver.into()).await;
        let timestamp = clip.step.wrapping_mul(u32::try_from(i)?);
        if jittery && rng.between(1, 100) == 1 {
            lost += 1;
        } else {
            sender
                .send(timestamp, &clip.packets[i % clip.packets.len()])
                .await?;
            sent += 1;
        }
        i += 1;
    }
    println!(
        "sent {sent} {} packets over {seconds} s ({} kHz, {} ms each): {stalls} stalls, \
         {lost} lost, worst delay {} ms",
        clip.audio_type,
        clip.clock_rate / 1000,
        packet_time.as_millis(),
        worst.as_millis()
    );
    tokio::time::sleep(Duration::from_secs(1)).await;
    client.teardown(Some(clip.stream_type)).await?;
    client.teardown(None).await?;
    commands.abort();
    Ok(())
}
