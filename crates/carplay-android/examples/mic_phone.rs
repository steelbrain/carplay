//! A simulated iPhone that opens a call stream and a Siri stream with the microphone, in the
//! formats an iPhone picks over Wi-Fi (Opus 48 kHz mono for `telephony`, Opus 24 kHz mono for
//! `speechRecognition`), and checks what the receiver sends back: one 20 ms Opus packet per RTP
//! packet, with RTP timestamps stepping at the stream's own rate (960 and 480); then a 16 kHz
//! PCM stream, which must still arrive as 20 ms of big-endian PCM (+320).
//!
//! ```sh
//! cargo ndk -t arm64-v8a -P 29 build -p carplay-android --example mic_phone --release
//! adb push target/aarch64-linux-android/release/examples/mic_phone /data/local/tmp/
//! adb shell /data/local/tmp/mic_phone 127.0.0.1:7000 3
//! ```

use std::net::SocketAddr;
use std::process::ExitCode;
use std::time::{Duration, Instant};

use carplay_airplay::rtp::RtpDecryptor;
use carplay_airplay::rtsp::{CONTENT_TYPE_PLIST, Request};
use carplay_hap::keys;
use carplay_sim::{ControlClient, EventClient, PhoneIdentity, TimingResponder};
use plist::{Dictionary, Value};
use tokio::net::UdpSocket;

type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;

#[tokio::main]
async fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().collect();
    let Some(target) = args.get(1).and_then(|a| a.parse::<SocketAddr>().ok()) else {
        eprintln!("usage: mic_phone <receiver-address:port> [seconds per stream]");
        return ExitCode::FAILURE;
    };
    let seconds = args.get(2).and_then(|s| s.parse().ok()).unwrap_or(3);
    match run(target, seconds).await {
        Ok(()) => {
            println!("all streams passed");
            ExitCode::SUCCESS
        }
        Err(err) => {
            println!("FAIL  {err}");
            ExitCode::FAILURE
        }
    }
}

/// The audio an Opus packet holds, in microseconds (RFC 6716 §3.1).
fn opus_duration_us(packet: &[u8]) -> Option<u32> {
    let toc = *packet.first()?;
    let config = usize::from(toc >> 3);
    let frame = match config {
        0..12 => [10_000, 20_000, 40_000, 60_000][config % 4],
        12..16 => [10_000, 20_000][config % 2],
        _ => [2_500, 5_000, 10_000, 20_000][config % 4],
    };
    let frames = match toc & 3 {
        0 => 1,
        1 | 2 => 2,
        _ => u32::from(*packet.get(1)? & 0x3F),
    };
    Some(frame * frames)
}

async fn run(target: SocketAddr, seconds: u64) -> Result<()> {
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

    // The PCM row (16 kHz mono) is what a wired or legacy session would pick.
    for (n, (audio_type, bit, rate, opus)) in [
        ("telephony", 30, 48_000u32, true),
        ("speechRecognition", 29, 24_000, true),
        ("default", 4, 16_000, false),
    ]
    .into_iter()
    .enumerate()
    {
        let socket = UdpSocket::bind(SocketAddr::new(local.ip(), 0)).await?;
        let connection_id = 0x3000 + i64::try_from(n)?;
        let mut stream = Dictionary::new();
        stream.insert("type".into(), Value::Integer(100.into()));
        stream.insert("audioType".into(), audio_type.into());
        stream.insert(
            "streamConnectionID".into(),
            Value::Integer(connection_id.into()),
        );
        stream.insert("audioFormat".into(), Value::Integer((1u64 << bit).into()));
        stream.insert("audioLatencyMs".into(), Value::Integer(80.into()));
        stream.insert("input".into(), true.into());
        stream.insert(
            "dataPort".into(),
            Value::Integer(i64::from(socket.local_addr()?.port()).into()),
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
            return Err(format!("{audio_type} SETUP answered {}", response.status).into());
        }

        // The receiver seals the microphone with its output key for this stream.
        let decryptor =
            RtpDecryptor::new(*keys::data_stream(&shared, connection_id.cast_unsigned()).encrypt);
        let step = rate / 50;
        let mut buffer = [0u8; 2048];
        let mut packets = 0u32;
        let mut previous: Option<u32> = None;
        let mut sizes = (usize::MAX, 0usize);
        let start = Instant::now();
        while start.elapsed() < Duration::from_secs(seconds) {
            let n = tokio::time::timeout(Duration::from_secs(3), socket.recv(&mut buffer))
                .await
                .map_err(|_| format!("{audio_type}: no microphone packet within 3 s"))??;
            let packet = decryptor.decrypt(&buffer[..n])?;
            if let Some(previous) = previous {
                let delta = packet.timestamp.wrapping_sub(previous);
                if delta != step {
                    return Err(format!(
                        "{audio_type}: timestamp stepped {delta}, expected {step}"
                    )
                    .into());
                }
            }
            let well_formed = if opus {
                opus_duration_us(&packet.payload) == Some(20_000)
            } else {
                packet.payload.len() == usize::try_from(step * 2)?
            };
            if !well_formed {
                return Err(format!(
                    "{audio_type}: payload is not 20 ms of audio ({} bytes, first {:02X?})",
                    packet.payload.len(),
                    packet.payload.first()
                )
                .into());
            }
            previous = Some(packet.timestamp);
            sizes = (
                sizes.0.min(packet.payload.len()),
                sizes.1.max(packet.payload.len()),
            );
            packets += 1;
        }
        let expected = u32::try_from(seconds)? * 50;
        if packets < expected * 8 / 10 {
            return Err(format!(
                "{audio_type}: {packets} packets in {seconds} s, expected about {expected}"
            )
            .into());
        }
        println!(
            "ok    {audio_type:<18} {} {} kHz: {packets} packets in {seconds} s, timestamps +{step}, {}-{} bytes",
            if opus { "Opus" } else { "PCM" },
            rate / 1000,
            sizes.0,
            sizes.1
        );
        client.teardown(Some(100)).await?;
    }
    client.teardown(None).await?;
    commands.abort();
    Ok(())
}
