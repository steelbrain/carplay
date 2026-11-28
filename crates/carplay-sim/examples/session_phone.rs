//! A simulated iPhone that holds a CarPlay session on a running receiver without video or
//! audio, to measure what a session costs besides its media:
//!
//! ```sh
//! session_phone 192.168.1.20:7000 60
//! ```
//!
//! It pairs, sets up the session (its timing port answers the receiver's clock requests),
//! opens the event channel and the iAP2 tunnel, and starts. Then, as an iPhone does, it sends
//! `POST /feedback` and a keep-alive every second and repeats its `modesChanged` every 3
//! seconds, while the iAP2 tunnel runs the bootstrap and answers the receiver's subscriptions
//! (Now Playing with artwork, route guidance, calls, power). After the given number of
//! seconds it tears the session down.
//!
//! For profiling, `--feedback-burst N` first sends N `POST /feedback` back to back, and
//! `--now-playing N` makes the phone send N Now Playing updates (the elapsed time moving on,
//! a new song every tenth) instead of one; `--artwork-bytes N` sends N bytes of artwork.

use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::process::ExitCode;
use std::time::{Duration, Instant};

use bytes::Bytes;
use carplay_iap2::control::now_playing::NowPlayingUpdate;
use carplay_iap2::device::{Device, DeviceConfig, DeviceSummary, sample_now_playing};
use carplay_sim::{
    ControlClient, EventClient, PhoneIdentity, SimError, TimingResponder, TunnelClient,
    iap2_payload,
};
use plist::{Dictionary, Value};
use tokio::net::UdpSocket;

type Result<T> = std::result::Result<T, Box<dyn std::error::Error + Send + Sync>>;

#[derive(Debug)]
struct Options {
    target: SocketAddr,
    seconds: u64,
    feedback_burst: u32,
    now_playing: usize,
    artwork_bytes: Option<usize>,
}

/// The address and the seconds, in that order, with the flags anywhere around them; a flag's
/// value is not one of them.
fn options() -> Option<Options> {
    let mut plain = Vec::new();
    let (mut feedback_burst, mut now_playing, mut artwork_bytes) = (0, 1, None);
    let mut args = std::env::args().skip(1);
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--feedback-burst" => feedback_burst = args.next()?.parse().ok()?,
            "--now-playing" => now_playing = args.next()?.parse().ok()?,
            "--artwork-bytes" => artwork_bytes = Some(args.next()?.parse().ok()?),
            _ if arg.starts_with("--") => return None,
            _ => plain.push(arg),
        }
    }
    let mut plain = plain.into_iter();
    Some(Options {
        target: plain.next()?.parse().ok()?,
        seconds: plain.next().map_or(Some(30), |s| s.parse().ok())?,
        feedback_burst,
        now_playing,
        artwork_bytes,
    })
}

#[tokio::main]
async fn main() -> ExitCode {
    let Some(options) = options() else {
        eprintln!(
            "usage: session_phone <receiver-address:port> [seconds] [--feedback-burst N] \
             [--now-playing N] [--artwork-bytes N]"
        );
        return ExitCode::FAILURE;
    };
    match run(&options).await {
        Ok(()) => ExitCode::SUCCESS,
        Err(err) => {
            println!("FAIL  {err}");
            ExitCode::FAILURE
        }
    }
}

/// `count` Now Playing updates: the elapsed time moves on a second each time, and every tenth
/// is a new song (a new persistent identifier and title).
fn now_playing_updates(count: usize) -> Vec<NowPlayingUpdate> {
    (0..count)
        .map(|i| {
            let mut update = sample_now_playing();
            if let Some(item) = update.media_item.as_mut() {
                let song = u64::try_from(i / 10).unwrap_or(u64::MAX);
                item.persistent_identifier = Some(0x0123_4567_0000_0000 + song);
                item.title = Some(format!("Simulated Song {song}"));
            }
            if let Some(playback) = update.playback.as_mut() {
                playback.elapsed_time_ms = Some(u32::try_from(i % 10 * 1000).unwrap_or(0));
            }
            update
        })
        .collect()
}

/// Artwork of `len` bytes that starts like a JPEG file.
fn artwork(len: usize) -> Bytes {
    let mut data: Vec<u8> = (0..len)
        .map(|i| u8::try_from(i * 31 % 251).unwrap_or(0))
        .collect();
    for (byte, magic) in data.iter_mut().zip([0xFF, 0xD8, 0xFF, 0xE0]) {
        *byte = magic;
    }
    Bytes::from(data)
}

/// What an iPhone reports while music plays from it and nothing else runs.
fn modes() -> Dictionary {
    let entry = |pairs: &[(&str, i64)]| {
        let mut d = Dictionary::new();
        for (key, value) in pairs {
            d.insert((*key).into(), Value::Integer((*value).into()));
        }
        Value::Dictionary(d)
    };
    let mut modes = Dictionary::new();
    modes.insert(
        "resources".into(),
        Value::Array(vec![
            entry(&[("resourceID", 1), ("entity", 1), ("permanentEntity", 1)]),
            entry(&[("resourceID", 2), ("entity", 1), ("permanentEntity", 1)]),
        ]),
    );
    let mut phone_call = Dictionary::new();
    phone_call.insert("appStateID".into(), Value::Integer(2.into()));
    phone_call.insert("state".into(), false.into());
    let mut turn_by_turn = Dictionary::new();
    turn_by_turn.insert("appStateID".into(), Value::Integer(3.into()));
    turn_by_turn.insert("state".into(), false.into());
    modes.insert(
        "appStates".into(),
        Value::Array(vec![
            Value::Dictionary(phone_call),
            Value::Dictionary(turn_by_turn),
            entry(&[("appStateID", 1), ("speechMode", -1)]),
        ]),
    );
    modes
}

/// Another of the receiver's ports, at `target`'s address. An IPv6 link-local address keeps
/// its scope, without which it cannot be reached.
fn at_port(target: SocketAddr, port: u16) -> SocketAddr {
    let mut addr = target;
    addr.set_port(port);
    addr
}

/// The phone's iAP2 side on the tunnel until `stop` fires (or is dropped): unlike
/// [`TunnelClient::run_device`], it carries on after the bootstrap, so the subscriptions
/// (and the artwork transfer) are answered for the whole session, a feedback burst included.
async fn run_device(
    mut tunnel: TunnelClient,
    mut commands: tokio::sync::mpsc::UnboundedReceiver<std::result::Result<Dictionary, SimError>>,
    config: DeviceConfig,
    mut stop: tokio::sync::oneshot::Receiver<()>,
) -> Result<DeviceSummary> {
    let mut device = Device::new(config);
    loop {
        while let Some(data) = device.poll_transmit(Instant::now()) {
            tunnel.send(&data).await?;
        }
        while device.poll_event().is_some() {}
        let wake = device.poll_timeout();
        let timer = tokio::time::sleep_until(wake.unwrap_or_else(Instant::now).into());
        tokio::select! {
            _ = &mut stop => return Ok(device.summary().clone()),
            command = commands.recv() => {
                // The channel's last item is the error that ended it, if one did.
                let command = command.ok_or("event channel closed")??;
                if let Some(data) = iap2_payload(&command) {
                    device.handle_input(&data, Instant::now());
                }
            }
            () = timer, if wake.is_some() => device.handle_timeout(Instant::now()),
        }
    }
}

async fn run(options: &Options) -> Result<()> {
    let target = options.target;
    let phone = PhoneIdentity::generate();
    let mut control = ControlClient::connect(target).await?;
    let accessory = control.pair_setup(&phone).await?;
    control.pair_verify(&phone, accessory.public_key).await?;
    control.auth_setup().await?;
    let shared = *control.shared_secret().ok_or("no shared secret")?;
    // On every address of the phone's family: an IPv6 link-local one cannot be bound
    // without its scope.
    let any: IpAddr = if target.is_ipv4() {
        Ipv4Addr::UNSPECIFIED.into()
    } else {
        Ipv6Addr::UNSPECIFIED.into()
    };
    let timing = TimingResponder::spawn(any).await?;
    let ports = control
        .setup_session(&phone, timing.port(), &["viewAreas", "iAPChannel"])
        .await?;
    let events = EventClient::connect(at_port(target, ports.event), &shared).await?;
    let commands = events.forward();
    control.record().await?;
    println!(
        "OK    session started; features {:?}",
        ports.enabled_features
    );

    let seed = 0x5EED;
    let tunnel_port = control.setup_iap2_tunnel(seed).await?;
    let tunnel = TunnelClient::connect(at_port(target, tunnel_port), &shared, seed).await?;
    let mut config = DeviceConfig {
        now_playing: now_playing_updates(options.now_playing),
        ..DeviceConfig::default()
    };
    if let Some(len) = options.artwork_bytes {
        config.artwork = Some(artwork(len));
    }
    let (stop, stopped) = tokio::sync::oneshot::channel();
    let device = tokio::spawn(run_device(tunnel, commands, config, stopped));

    if options.feedback_burst > 0 {
        let started = Instant::now();
        for _ in 0..options.feedback_burst {
            control.feedback().await?;
        }
        let took = started.elapsed();
        println!(
            "OK    {} feedback requests in {took:?} ({:?} each)",
            options.feedback_burst,
            took / options.feedback_burst
        );
    }

    let keep_alive = match ports.keep_alive {
        Some(port) => {
            let socket = UdpSocket::bind(SocketAddr::new(any, 0)).await?;
            socket.connect(at_port(target, port)).await?;
            Some(socket)
        }
        None => None,
    };
    let limit = Duration::from_secs(options.seconds);
    let started = Instant::now();
    let mut second = tokio::time::interval(Duration::from_secs(1));
    let mut round = 0u64;
    while started.elapsed() < limit {
        second.tick().await;
        control.feedback().await?;
        if let Some(socket) = &keep_alive {
            socket.send(&[0u8; 16]).await?;
        }
        if round.is_multiple_of(3) {
            control.command("modesChanged", modes()).await?;
        }
        round += 1;
    }
    // The rounds are at 0 s, 1 s, ... and the last at `limit`: one more than the seconds.
    let seconds = started.elapsed().as_secs();

    let _ = stop.send(());
    let summary = device.await??;
    println!(
        "OK    iAP2: bootstrap {}, now playing asked {}, artwork {:?}",
        summary.bootstrap_complete(),
        summary.now_playing_request.is_some(),
        summary.artwork_result
    );
    control.teardown(None).await?;
    println!("OK    {seconds} s of session, torn down");
    Ok(())
}
