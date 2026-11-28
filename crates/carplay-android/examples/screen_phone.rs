//! A simulated iPhone that streams a real H.264 clip to a running receiver, to check the
//! app's video path (MediaCodec on the CarPlay screen) and touch input in an emulator:
//!
//! ```sh
//! ffmpeg -f lavfi -i testsrc2=size=1920x864:rate=30 -t 4 -c:v libx264 -profile:v baseline \
//!     -pix_fmt yuv420p -g 30 -bsf:v h264_mp4toannexb -f h264 clip.h264
//! cargo ndk -t arm64-v8a -P 29 build -p carplay-android --example screen_phone --release
//! adb push clip.h264 target/aarch64-linux-android/release/examples/screen_phone /data/local/tmp/
//! adb shell /data/local/tmp/screen_phone 127.0.0.1:7000 /data/local/tmp/clip.h264 20
//! ```
//!
//! It pairs, sets up a session and the screen, sends the clip's SPS and PPS as `avcC`, then
//! loops the clip at 30 frames per second for the given number of seconds, printing every
//! command the receiver sends (touches arrive as `hidSendReport`).
//!
//! With `--key-frames-on-request` it plays a clip with a single key frame, as an iPhone streams:
//! a key frame at the start and again only when the receiver asks with `forceKeyFrame` (the
//! clip then goes back to its key frame), so a decoder that starts over mid-stream shows
//! nothing good until it asks. A long still clip suits it:
//!
//! ```sh
//! ffmpeg -f lavfi -i smptebars=size=1280x800:rate=30 -t 120 -c:v libx264 -profile:v baseline \
//!     -pix_fmt yuv420p -x264-params keyint=infinite:scenecut=0 -bsf:v h264_mp4toannexb \
//!     -f h264 bars.h264
//! ```
//!
//! With `--host-screen-at <seconds>` it taps the dock's host-app icon then (`requestUI` to the
//! receiver). When the receiver takes the screen (`changeModes`), it tears its screen stream
//! down (`TEARDOWN` of type 110) and sends nothing, as an iPhone that gave the screen up; when
//! the receiver asks for CarPlay again (`requestUI`), it sets the screen up again and starts
//! over from a key frame. `--give-up-screen` does the same without the tap, for a receiver that
//! takes the screen by itself (Back held on a remote).
//!
//! With `--still <seconds>` it keeps the screen set up that long after the clip and sends no
//! frames, as an iPhone whose screen does not change, before it ends the session.

use std::net::SocketAddr;
use std::process::ExitCode;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU8, Ordering};
use std::time::{Duration, Instant};

use carplay_sim::{ControlClient, EventClient, PhoneIdentity, ScreenSender, TimingResponder};
use plist::Value;

type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;

const FPS: u64 = 30;

#[tokio::main]
async fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().collect();
    let (Some(target), Some(clip)) = (
        args.get(1).and_then(|a| a.parse::<SocketAddr>().ok()),
        args.get(2),
    ) else {
        eprintln!("usage: screen_phone <receiver-address:port> <clip.h264> [seconds]");
        return ExitCode::FAILURE;
    };
    let seconds = args.get(3).and_then(|s| s.parse().ok()).unwrap_or(20);
    let on_request = args.iter().any(|a| a == "--key-frames-on-request");
    let host_screen_at = args
        .iter()
        .position(|a| a == "--host-screen-at")
        .and_then(|i| args.get(i + 1))
        .and_then(|s| s.parse::<u64>().ok())
        .map(Duration::from_secs);
    let give_up = host_screen_at.is_some() || args.iter().any(|a| a == "--give-up-screen");
    let still = args
        .iter()
        .position(|a| a == "--still")
        .and_then(|i| args.get(i + 1))
        .and_then(|s| s.parse::<u64>().ok())
        .map_or(Duration::ZERO, Duration::from_secs);
    match run(
        target,
        clip,
        seconds,
        on_request,
        host_screen_at,
        give_up,
        still,
    )
    .await
    {
        Ok(()) => ExitCode::SUCCESS,
        Err(err) => {
            println!("FAIL  {err}");
            ExitCode::FAILURE
        }
    }
}

/// NAL units of an Annex-B stream, without start codes.
fn nal_units(data: &[u8]) -> Vec<&[u8]> {
    let mut starts = Vec::new();
    let mut i = 0;
    while i + 3 <= data.len() {
        if data[i..].starts_with(&[0, 0, 1]) {
            starts.push(i + 3);
            i += 3;
        } else {
            i += 1;
        }
    }
    let mut units = Vec::new();
    for (n, &start) in starts.iter().enumerate() {
        let mut end = starts.get(n + 1).map_or(data.len(), |&next| next - 3);
        // A four-byte start code leaves a zero before the next three-byte one.
        while end > start && data[end - 1] == 0 && n + 1 < starts.len() {
            end -= 1;
        }
        units.push(&data[start..end]);
    }
    units
}

/// The SPS, the PPS, and the access units (one slice per frame) as length-prefixed NAL units,
/// each with whether it is a key frame (IDR).
struct Clip {
    sps: Vec<u8>,
    pps: Vec<u8>,
    frames: Vec<(Vec<u8>, bool)>,
}

fn split(data: &[u8]) -> Result<Clip> {
    let (mut sps, mut pps) = (None, None);
    let mut frames = Vec::new();
    let mut current = Vec::new();
    for unit in nal_units(data) {
        let Some(&header) = unit.first() else {
            continue;
        };
        match header & 0x1F {
            7 => sps = Some(unit.to_vec()),
            8 => pps = Some(unit.to_vec()),
            9 => {}
            kind => {
                current.extend_from_slice(&u32::try_from(unit.len())?.to_be_bytes());
                current.extend_from_slice(unit);
                if kind == 1 || kind == 5 {
                    frames.push((std::mem::take(&mut current), kind == 5));
                }
            }
        }
    }
    let sps = sps.ok_or("no SPS in the clip")?;
    let pps = pps.ok_or("no PPS in the clip")?;
    if sps.len() < 4 || frames.is_empty() {
        return Err("clip too short".into());
    }
    Ok(Clip { sps, pps, frames })
}

fn avcc(sps: &[u8], pps: &[u8]) -> Result<Vec<u8>> {
    let mut out = vec![1, sps[1], sps[2], sps[3], 0xFF, 0xE1];
    out.extend_from_slice(&u16::try_from(sps.len())?.to_be_bytes());
    out.extend_from_slice(sps);
    out.push(1);
    out.extend_from_slice(&u16::try_from(pps.len())?.to_be_bytes());
    out.extend_from_slice(pps);
    Ok(out)
}

/// Microseconds as NTP 32.32 (the screen stream's timestamps).
fn ntp(micros: u64) -> u64 {
    let seconds = micros / 1_000_000;
    let fraction = ((micros % 1_000_000) << 32) / 1_000_000;
    (seconds << 32) | fraction
}

/// Where the simulated phone is with the host screen (`--host-screen-at`).
const PHONE_SCREEN: u8 = 0;
/// The receiver took the screen: tear the screen stream down.
const TAKEN: u8 = 1;
/// The screen stream is down.
const GIVEN_UP: u8 = 2;
/// The receiver asked for CarPlay again: set the screen up again.
const ASKED_BACK: u8 = 3;

#[allow(clippy::too_many_lines)]
async fn run(
    target: SocketAddr,
    clip: &str,
    seconds: u64,
    on_request: bool,
    host_screen_at: Option<Duration>,
    give_up: bool,
    still: Duration,
) -> Result<()> {
    let data = std::fs::read(clip)?;
    let Clip { sps, pps, frames } = split(&data)?;
    println!("clip: {} frames, SPS {} bytes", frames.len(), sps.len());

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
    let info = client.info().await?;
    let display = info
        .get("displays")
        .and_then(Value::as_array)
        .and_then(|d| d.first())
        .and_then(Value::as_dictionary)
        .ok_or("no display in /info")?;
    let uuid = display
        .get("uuid")
        .and_then(Value::as_string)
        .unwrap_or_default()
        .to_owned();
    let size = |key: &str| {
        display
            .get(key)
            .and_then(Value::as_signed_integer)
            .unwrap_or(0)
    };
    println!(
        "receiver screen {} x {}",
        size("widthPixels"),
        size("heightPixels")
    );

    let mut screen_id = 0x5ce5_0002;
    #[allow(clippy::cast_precision_loss)]
    let (width, height) = (size("widthPixels") as f32, size("heightPixels") as f32);
    let config = avcc(&sps, &pps)?;
    let mut screen = Some(
        open_screen(
            &mut client,
            target,
            &shared,
            screen_id,
            &uuid,
            &config,
            width,
            height,
        )
        .await?,
    );
    client.record().await?;

    // Print what the receiver sends while the clip plays; note key-frame requests and the
    // host screen.
    let wanted = Arc::new(AtomicBool::new(true));
    let asked = wanted.clone();
    let host = Arc::new(AtomicU8::new(PHONE_SCREEN));
    let host_seen = host.clone();
    let host_asked = Arc::new(AtomicBool::new(false));
    let printer = tokio::spawn(async move {
        while let Ok(command) = events.next_command().await {
            let kind = command
                .get("type")
                .and_then(Value::as_string)
                .unwrap_or("?")
                .to_owned();
            let params = command
                .iter()
                .filter(|(k, _)| k.as_str() != "type")
                .map(|(k, v)| match v {
                    Value::Data(d) => format!("{k}={d:02X?}"),
                    other => format!("{k}={other:?}"),
                })
                .collect::<Vec<_>>()
                .join(" ");
            println!("event {kind} {params}");
            if kind == "forceKeyFrame" {
                asked.store(true, Ordering::SeqCst);
            }
            if kind == "changeModes" && give_up && takes_screen(&command) {
                let _ = host_seen.compare_exchange(
                    PHONE_SCREEN,
                    TAKEN,
                    Ordering::SeqCst,
                    Ordering::SeqCst,
                );
            }
            if kind == "requestUI" {
                let _ = host_seen.compare_exchange(
                    GIVEN_UP,
                    ASKED_BACK,
                    Ordering::SeqCst,
                    Ordering::SeqCst,
                );
            }
        }
    });

    let start = Instant::now();
    let period = Duration::from_micros(1_000_000 / FPS);
    let first_key = frames.iter().position(|(_, key)| *key).unwrap_or(0);
    let mut sent: u64 = 0;
    let mut position = 0;
    while start.elapsed() < Duration::from_secs(seconds) {
        if let Some(at) = host_screen_at
            && start.elapsed() >= at
            && !host_asked.swap(true, Ordering::SeqCst)
        {
            println!(
                "host-app icon tapped at {:.3} s",
                start.elapsed().as_secs_f64()
            );
            client
                .command("requestUI", plist::Dictionary::new())
                .await?;
        }
        match host.load(Ordering::SeqCst) {
            TAKEN => {
                println!("screen taken: tearing the screen stream down");
                client.teardown(Some(110)).await?;
                screen = None;
                host.store(GIVEN_UP, Ordering::SeqCst);
            }
            ASKED_BACK => {
                println!("CarPlay asked for again: setting the screen up again");
                screen_id += 1;
                screen = Some(
                    open_screen(
                        &mut client,
                        target,
                        &shared,
                        screen_id,
                        &uuid,
                        &config,
                        width,
                        height,
                    )
                    .await?,
                );
                // A new screen stream starts with a key frame, with or without
                // --key-frames-on-request.
                position = first_key;
                wanted.store(true, Ordering::SeqCst);
                host.store(PHONE_SCREEN, Ordering::SeqCst);
            }
            _ => {}
        }
        // As an iPhone: a key frame when asked (the start counts as asked). The clip goes back
        // to its first key frame, so the frames after it follow on from it.
        if let Some(screen) = &mut screen {
            if on_request && wanted.swap(false, Ordering::SeqCst) {
                position = first_key;
                println!("key frame sent at {:.3} s", start.elapsed().as_secs_f64());
            }
            let (frame, _) = &frames[position % frames.len()];
            screen
                .send_frame(frame, ntp(sent * 1_000_000 / FPS))
                .await?;
        }
        position += 1;
        sent += 1;
        let due = start + period * u32::try_from(sent)?;
        tokio::time::sleep_until(tokio::time::Instant::from_std(due)).await;
    }
    println!("sent {sent} frames");
    if !still.is_zero() {
        println!("no frames for {} s", still.as_secs());
        tokio::time::sleep(still).await;
    }
    client.teardown(None).await?;
    printer.abort();
    Ok(())
}

/// Whether a `changeModes` takes the main screen (resource 1, transfer type 1).
fn takes_screen(command: &plist::Dictionary) -> bool {
    command
        .get("params")
        .and_then(Value::as_dictionary)
        .and_then(|p| p.get("resources"))
        .and_then(Value::as_array)
        .is_some_and(|resources| {
            resources.iter().filter_map(Value::as_dictionary).any(|r| {
                r.get("resourceID").and_then(Value::as_signed_integer) == Some(1)
                    && r.get("transferType").and_then(Value::as_signed_integer) == Some(1)
            })
        })
}

/// Sets the main screen up and sends its configuration.
#[allow(clippy::too_many_arguments)]
async fn open_screen(
    client: &mut ControlClient,
    target: SocketAddr,
    shared: &[u8; 32],
    screen_id: i64,
    uuid: &str,
    config: &[u8],
    width: f32,
    height: f32,
) -> Result<ScreenSender> {
    let port = client.setup_screen(screen_id, uuid).await?;
    let mut screen =
        ScreenSender::connect(SocketAddr::new(target.ip(), port), shared, screen_id).await?;
    screen.send_config(config, width, height).await?;
    Ok(screen)
}
