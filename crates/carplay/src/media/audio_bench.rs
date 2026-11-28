//! Benchmarks of the sound path, both ways, against a simulated phone (ignored by default).
//!
//! The receiver runs as the app runs it: a multi-thread runtime, [`Media`] with playback (and
//! the microphone for a call), the playback clock. The phone runs on a thread of its own and
//! sends real packets in real time:
//!
//! - `music`: AAC-LC 48 kHz stereo on stream 102 (`media`, 1 s latency), 1024 frames a
//!   packet, from the ADTS file in `CARPLAY_BENCH_AAC`, for example
//!   `ffmpeg -i song.flac -ar 48000 -ac 2 -c:a aac -b:a 256k -f adts music.aac`.
//! - `call`: Opus 48 kHz mono in 20 ms packets on stream 100 (`telephony`, 80 ms, microphone
//!   on), encoded here from the raw speech in `CARPLAY_BENCH_SPEECH` (48 kHz mono 16-bit
//!   little-endian). The microphone is the default capture device.
//!
//! ```text
//! CARPLAY_BENCH_AAC=music.aac CARPLAY_BENCH_SECS=60 \
//!   cargo test -p carplay --release -- --ignored --nocapture audio_bench::music
//! ```
//!
//! After a 3 s warm-up, it prints each receiver thread's CPU time and context switches per
//! second (from `/proc`), the phone's thread left out, and what the phone sent and got back.

use std::collections::BTreeMap;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::sync::mpsc as std_mpsc;
use std::time::{Duration, Instant};

use carplay_airplay::Receiver;
use carplay_airplay::rtsp::{CONTENT_TYPE_PLIST, Request};
use carplay_sim::{AudioSender, ControlClient, EventClient, PhoneIdentity, TimingResponder};
use plist::{Dictionary, Value};

use super::Media;
use super::tests::services;

const LOCALHOST: IpAddr = IpAddr::V4(Ipv4Addr::LOCALHOST);
const WARM_UP: Duration = Duration::from_secs(3);

/// What the phone streams.
struct Workload {
    packets: Vec<Vec<u8>>,
    /// RTP ticks per packet (48 kHz).
    step: u32,
    stream_type: i64,
    audio_type: &'static str,
    format_bit: u32,
    latency_ms: i64,
    microphone: bool,
}

fn seconds() -> u64 {
    std::env::var("CARPLAY_BENCH_SECS")
        .ok()
        .and_then(|s| s.parse().ok())
        .unwrap_or(30)
}

/// Raw AAC frames from ADTS.
fn adts_frames(data: &[u8]) -> Vec<Vec<u8>> {
    let mut frames = Vec::new();
    let mut at = 0;
    while let Some(h) = data.get(at..at + 7) {
        assert!(h[0] == 0xFF && h[1] & 0xF0 == 0xF0, "no ADTS sync at {at}");
        let header = if h[1] & 1 == 1 { 7 } else { 9 };
        let length =
            (usize::from(h[3] & 3) << 11) | (usize::from(h[4]) << 3) | usize::from(h[5] >> 5);
        let Some(frame) = data.get(at + header..at + length) else {
            break;
        };
        frames.push(frame.to_vec());
        at += length;
    }
    frames
}

/// 20 ms Opus packets of 48 kHz mono speech, as the phone sends a call.
fn opus_packets(speech: &[u8]) -> Vec<Vec<u8>> {
    let mut encoder = carplay_media::OpusEncoder::new(48_000, 1).expect("an Opus encoder");
    let samples: Vec<i16> = speech
        .as_chunks::<2>()
        .0
        .iter()
        .map(|pair| i16::from_le_bytes(*pair))
        .collect();
    samples
        .as_chunks::<960>()
        .0
        .iter()
        .map(|frame| encoder.encode(frame).expect("an Opus packet").to_vec())
        .collect()
}

/// Per thread: name, CPU time and voluntary and involuntary context switches so far.
fn thread_stats() -> BTreeMap<u32, (String, u64, u64, u64)> {
    let mut stats = BTreeMap::new();
    for entry in std::fs::read_dir("/proc/self/task").expect("/proc") {
        let path = entry.expect("a task").path();
        let Some(tid) = path
            .file_name()
            .and_then(|n| n.to_str())
            .and_then(|n| n.parse().ok())
        else {
            continue;
        };
        let read = |file| std::fs::read_to_string(path.join(file)).unwrap_or_default();
        let name = read("comm").trim().to_owned();
        let cpu_ns = read("schedstat")
            .split_whitespace()
            .next()
            .and_then(|n| n.parse().ok())
            .unwrap_or(0);
        let status = read("status");
        let field = |key: &str| {
            status
                .lines()
                .find_map(|line| line.strip_prefix(key))
                .and_then(|v| v.trim().parse().ok())
                .unwrap_or(0)
        };
        let voluntary = field("voluntary_ctxt_switches:");
        let involuntary = field("nonvoluntary_ctxt_switches:");
        stats.insert(tid, (name, cpu_ns, voluntary, involuntary));
    }
    stats
}

#[allow(clippy::cast_precision_loss)]
fn report(
    before: &BTreeMap<u32, (String, u64, u64, u64)>,
    after: &BTreeMap<u32, (String, u64, u64, u64)>,
    elapsed: Duration,
    packets: u64,
) {
    let mut by_name: BTreeMap<String, (u64, u64, u64, usize)> = BTreeMap::new();
    for (tid, (name, cpu, voluntary, involuntary)) in after {
        let (_, cpu0, voluntary0, involuntary0) =
            before.get(tid).cloned().unwrap_or((String::new(), 0, 0, 0));
        let entry = by_name.entry(name.clone()).or_default();
        entry.0 += cpu - cpu0;
        entry.1 += voluntary - voluntary0;
        entry.2 += involuntary - involuntary0;
        entry.3 += 1;
    }
    let secs = elapsed.as_secs_f64();
    println!(
        "{:<20} {:>7} {:>10} {:>9} {:>9}",
        "thread", "threads", "cpu ms/s", "vol cs/s", "inv cs/s"
    );
    let (mut cpu_total, mut cs_total) = (0u64, 0u64);
    for (name, (cpu, voluntary, involuntary, count)) in &by_name {
        if name == "phone" || name.starts_with("media::audio_be") {
            continue;
        }
        cpu_total += cpu;
        cs_total += voluntary + involuntary;
        println!(
            "{name:<20} {count:>7} {:>10.3} {:>9.1} {:>9.1}",
            *cpu as f64 / 1e6 / secs,
            *voluntary as f64 / secs,
            *involuntary as f64 / secs,
        );
    }
    println!(
        "receiver total: {:.3} ms CPU/s, {:.1} context switches/s; per packet {:.1} us CPU, \
         {:.2} context switches ({packets} packets in {secs:.1} s)",
        cpu_total as f64 / 1e6 / secs,
        cs_total as f64 / secs,
        cpu_total as f64 / 1e3 / packets.max(1) as f64,
        cs_total as f64 / packets.max(1) as f64,
    );
}

/// What the phone did: packets sent in the measured window, microphone packets received.
#[derive(Debug, Default)]
struct Sent {
    measured: u64,
    total: u64,
    microphone: u64,
    microphone_bytes: u64,
}

/// The simulated phone: sets up a session and the stream, then streams for `secs`. Sends
/// `()` on `marks` when the warm-up ends and again when the measured window ends.
async fn phone(
    control: SocketAddr,
    workload: Workload,
    secs: u64,
    marks: std_mpsc::Sender<()>,
) -> Sent {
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
    let commands = tokio::spawn(async move { while events.next_command().await.is_ok() {} });
    client.record().await.unwrap();

    let mic = tokio::net::UdpSocket::bind((LOCALHOST, 0)).await.unwrap();
    let connection_id = 0x4000i64;
    let mut stream = Dictionary::new();
    stream.insert("type".into(), Value::Integer(workload.stream_type.into()));
    stream.insert("audioType".into(), workload.audio_type.into());
    stream.insert(
        "streamConnectionID".into(),
        Value::Integer(connection_id.into()),
    );
    stream.insert(
        "audioFormat".into(),
        Value::Integer((1u64 << workload.format_bit).into()),
    );
    stream.insert(
        "audioLatencyMs".into(),
        Value::Integer(workload.latency_ms.into()),
    );
    if workload.microphone {
        stream.insert("input".into(), Value::Boolean(true));
        let port = mic.local_addr().unwrap().port();
        stream.insert("dataPort".into(), Value::Integer(port.into()));
    }
    let mut body = Dictionary::new();
    body.insert(
        "streams".into(),
        Value::Array(vec![Value::Dictionary(stream)]),
    );
    let mut bytes = Vec::new();
    plist::to_writer_binary(&mut bytes, &Value::Dictionary(body)).unwrap();
    let request = Request::new("SETUP", &format!("rtsp://{control}/1234567"), "RTSP/1.0")
        .with_body(CONTENT_TYPE_PLIST, bytes);
    let response = client.request(request).await.unwrap();
    assert_eq!(response.status, 200);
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
        .expect("a data port");
    let mut sender = AudioSender::new(
        SocketAddr::new(LOCALHOST, data_port),
        &shared,
        connection_id,
        u8::try_from(workload.stream_type).unwrap(),
    )
    .await
    .unwrap();
    let total = Duration::from_secs(secs) + WARM_UP;
    // Ends 1 s after the last microphone packet; with none at all, 1 s after the stream
    // ends, so the run reports that instead of waiting for one.
    let counter = tokio::spawn(async move {
        let give_up = Instant::now() + total + Duration::from_secs(1);
        let mut buffer = [0u8; 2048];
        let (mut packets, mut bytes) = (0u64, 0u64);
        loop {
            match tokio::time::timeout(Duration::from_secs(1), mic.recv_from(&mut buffer)).await {
                Ok(Ok((len, _))) => {
                    packets += 1;
                    bytes += len as u64;
                }
                Ok(Err(_)) => break,
                Err(_) if packets > 0 || Instant::now() >= give_up => break,
                Err(_) => {}
            }
        }
        (packets, bytes)
    });

    let packet_time = Duration::from_secs_f64(f64::from(workload.step) / 48_000.0);
    let start = Instant::now();
    let mut sent = Sent::default();
    let mut warmed = false;
    for i in 0u32.. {
        let due = start + packet_time * i;
        if due - start >= total {
            break;
        }
        if !warmed && due - start >= WARM_UP {
            warmed = true;
            let _ = marks.send(());
        }
        tokio::time::sleep_until(due.into()).await;
        let packet = &workload.packets[i as usize % workload.packets.len()];
        sender
            .send(workload.step.wrapping_mul(i), packet)
            .await
            .unwrap();
        sent.total += 1;
        sent.measured += u64::from(warmed);
    }
    let _ = marks.send(());
    tokio::time::sleep(Duration::from_millis(500)).await;
    client.teardown(Some(workload.stream_type)).await.unwrap();
    if workload.microphone {
        (sent.microphone, sent.microphone_bytes) = counter.await.unwrap();
    }
    client.teardown(None).await.unwrap();
    commands.abort();
    sent
}

fn run(workload: Workload) {
    let _ = tracing_subscriber::fmt()
        .with_env_filter(tracing_subscriber::EnvFilter::from_default_env())
        .try_init();
    let secs = seconds();
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .thread_name("carplay")
        .build()
        .unwrap();
    let (receiver, mut events) = runtime
        .block_on(async { Receiver::bind(services(), 0) })
        .unwrap();
    let control = SocketAddr::new(LOCALHOST, receiver.local_addr().unwrap().port());
    let microphone = workload.microphone;
    let mut media = Media::new(None, true, microphone);
    media.set_playback_clock(receiver.playback_clock());
    runtime.spawn(receiver.serve());
    let routed = runtime.spawn(async move {
        while let Some(event) = events.recv().await {
            media.on_session_event(&event);
        }
    });

    let (marks_tx, marks) = std_mpsc::channel();
    let phone = std::thread::Builder::new()
        .name("phone".into())
        .spawn(move || {
            tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .unwrap()
                .block_on(phone(control, workload, secs, marks_tx))
        })
        .unwrap();
    marks.recv().unwrap();
    let (before, from) = (thread_stats(), Instant::now());
    marks.recv().unwrap();
    let (after, elapsed) = (thread_stats(), from.elapsed());
    let sent = phone.join().unwrap();
    report(&before, &after, elapsed, sent.measured);
    println!("phone: {sent:?}");
    if microphone {
        assert!(
            sent.microphone > 0,
            "no microphone packets reached the phone"
        );
    }
    routed.abort();
    runtime.shutdown_timeout(Duration::from_secs(2));
}

#[test]
#[ignore = "a benchmark: needs CARPLAY_BENCH_AAC and an audio device"]
fn music() {
    let path = std::env::var("CARPLAY_BENCH_AAC").expect("CARPLAY_BENCH_AAC: an ADTS file");
    let packets = adts_frames(&std::fs::read(path).unwrap());
    assert!(!packets.is_empty(), "no AAC frames");
    run(Workload {
        packets,
        step: 1024,
        stream_type: 102,
        audio_type: "media",
        format_bit: 23,
        latency_ms: 1000,
        microphone: false,
    });
}

#[test]
#[ignore = "a benchmark: needs CARPLAY_BENCH_SPEECH and audio devices"]
fn call() {
    let path = std::env::var("CARPLAY_BENCH_SPEECH")
        .expect("CARPLAY_BENCH_SPEECH: raw 48 kHz mono s16le speech");
    let packets = opus_packets(&std::fs::read(path).unwrap());
    assert!(!packets.is_empty(), "no speech");
    run(Workload {
        packets,
        step: 960,
        stream_type: 100,
        audio_type: "telephony",
        format_bit: 30,
        latency_ms: 80,
        microphone: true,
    });
}
