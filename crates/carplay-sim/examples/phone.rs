//! A simulated iPhone that drives a running receiver over the network, for smoke tests on
//! real hardware: join the receiver's Wi-Fi, then
//!
//! ```sh
//! cargo run -p carplay-sim --example phone -- 10.122.81.1:7000
//! ```
//!
//! It pairs, checks the receiver's MFi signature against the certificate it sends, sets up
//! a session and a screen stream, records and waits for the receiver's first commands, sets
//! up the iAP2 tunnel, runs the iAP2 bootstrap over it, and tears down. Each step prints
//! `ok` or the error; the exit status is non-zero on the first failure.

use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::process::ExitCode;
use std::time::Duration;

use carplay_sim::{ControlClient, EventClient, PhoneIdentity, ScreenSender, TimingResponder};
use p256::ecdsa::Signature;
use p256::ecdsa::signature::hazmat::PrehashVerifier;
use plist::Value;

type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;

/// Key salt for the iAP2 tunnel stream.
const SEED: i64 = 0x0C0F_FEE0;

#[tokio::main]
async fn main() -> ExitCode {
    let Some(target) = std::env::args()
        .nth(1)
        .and_then(|a| a.parse::<SocketAddr>().ok())
    else {
        eprintln!("usage: phone <receiver-address:port>, e.g. 10.122.81.1:7000");
        return ExitCode::FAILURE;
    };
    match run(target).await {
        Ok(()) => {
            println!("all steps passed");
            ExitCode::SUCCESS
        }
        Err(err) => {
            println!("FAIL  {err}");
            ExitCode::FAILURE
        }
    }
}

fn ok(step: &str, detail: impl std::fmt::Display) {
    println!("ok    {step:<16} {detail}");
}

/// Another of the receiver's ports, at `target`'s address. An IPv6 link-local address keeps
/// its scope, without which it cannot be reached.
fn at_port(target: SocketAddr, port: u16) -> SocketAddr {
    let mut addr = target;
    addr.set_port(port);
    addr
}

async fn run(target: SocketAddr) -> Result<()> {
    let phone = PhoneIdentity::generate();
    let mut client = ControlClient::connect(target).await?;
    let local = client.local_addr()?;
    ok("connect", format!("{local} -> {target}"));

    let accessory = client.pair_setup(&phone).await?;
    ok(
        "pair-setup",
        format!(
            "receiver pairing id {}",
            String::from_utf8_lossy(&accessory.id)
        ),
    );
    client.pair_verify(&phone, accessory.public_key).await?;
    ok("pair-verify", "control channel encrypted");

    let proof = client.auth_setup().await?;
    let key = carplay_mfi::certificate_public_key(&proof.certificate)?;
    let signature = Signature::from_slice(&proof.signature)?;
    key.verify_prehash(&proof.signed_digest, &signature)?;
    ok(
        "auth-setup",
        format!(
            "{}-byte certificate; signature verifies against its key",
            proof.certificate.len()
        ),
    );

    let shared = *client.shared_secret().ok_or("no shared secret")?;
    // On every address of the phone's family: an IPv6 link-local one cannot be bound
    // without its scope.
    let any: IpAddr = if local.is_ipv4() {
        Ipv4Addr::UNSPECIFIED.into()
    } else {
        Ipv6Addr::UNSPECIFIED.into()
    };
    let timing = TimingResponder::spawn(any).await?;
    let ports = client
        .setup_session(&phone, timing.port(), &["viewAreas", "iAPChannel"])
        .await?;
    ok(
        "session SETUP",
        format!("event port {}, timing port {}", ports.event, ports.timing),
    );
    let events = EventClient::connect(at_port(target, ports.event), &shared).await?;

    let info = client.info().await?;
    let name = info.get("name").and_then(Value::as_string).unwrap_or("?");
    ok("/info", format!("name {name:?}"));

    let display = info
        .get("displays")
        .and_then(Value::as_array)
        .and_then(|d| d.first())
        .and_then(Value::as_dictionary)
        .and_then(|d| d.get("uuid"))
        .and_then(Value::as_string)
        .unwrap_or_default()
        .to_owned();
    let screen_id = 0x5ce5_0001;
    let screen_port = client.setup_screen(screen_id, &display).await?;
    let mut screen =
        ScreenSender::connect(at_port(target, screen_port), &shared, screen_id).await?;
    // A real 64x64 H.264 stream's avcC is not needed for a smoke test; the receiver only
    // forwards it to the decoder.
    screen
        .send_config(
            &[
                1, 0x42, 0xC0, 0x1E, 0xFF, 0xE1, 0, 4, 0x67, 0x42, 0xC0, 0x1E, 1, 0, 4, 0x68, 0xCE,
                0x3C, 0x80,
            ],
            64.0,
            64.0,
        )
        .await?;
    ok(
        "screen SETUP",
        format!("data port {screen_port}, config sent"),
    );

    // RECORD releases the commands queued since the screen SETUP. They are read here,
    // before the tunnel opens: `run_device` passes over every command that is not iAP2.
    client.record().await?;
    let mut commands = events.forward();
    let mut seen = Vec::new();
    while !(seen.iter().any(|k| k == "requestUI") && seen.iter().any(|k| k == "forceKeyFrame")) {
        let command = tokio::time::timeout(Duration::from_secs(10), commands.recv())
            .await
            .map_err(|_| format!("no requestUI/forceKeyFrame after RECORD (saw {seen:?})"))?
            .ok_or("event channel closed")??;
        if let Some(kind) = command.get("type").and_then(Value::as_string) {
            seen.push(kind.to_owned());
        }
    }
    ok("RECORD", format!("receiver sent {}", seen.join(", ")));

    // iAP2 goes to the phone as `iAPSendMessage` commands, which wait for RECORD.
    let tunnel_port = client.setup_iap2_tunnel(SEED).await?;
    let mut tunnel =
        carplay_sim::TunnelClient::connect(at_port(target, tunnel_port), &shared, SEED).await?;
    // Like a phone, `/feedback` every second meanwhile: the receiver ends a session that has
    // gone quiet for 15 s, which would hide a slow bootstrap behind a closed event channel.
    let bootstrap = tunnel.run_device(
        &mut commands,
        carplay_iap2::device::DeviceConfig::default(),
        Duration::from_secs(20),
    );
    tokio::pin!(bootstrap);
    let mut feedback = tokio::time::interval(Duration::from_secs(1));
    let summary = loop {
        tokio::select! {
            summary = &mut bootstrap => break summary?,
            _ = feedback.tick() => client.feedback().await?,
        }
    };
    if !summary.problems.is_empty() {
        return Err(format!("iAP2 problems: {:?}", summary.problems).into());
    }
    if summary.authenticated != Some(true) {
        return Err(format!("iAP2 authentication: {:?}", summary.authenticated).into());
    }
    if !summary.bootstrap_complete() {
        return Err(format!("iAP2 bootstrap incomplete: {summary:?}").into());
    }
    ok(
        "iAP2 tunnel",
        format!(
            "authenticated; Wi-Fi {:?} channel {}; start-session {}",
            summary
                .wifi
                .as_ref()
                .map(|w| w.ssid.clone())
                .unwrap_or_default(),
            summary.wifi.as_ref().and_then(|w| w.channel).unwrap_or(0),
            if summary.start_session.is_some() {
                "received"
            } else {
                "not received"
            }
        ),
    );

    client.feedback().await?;
    client.teardown(None).await?;
    ok("TEARDOWN", "session closed");
    Ok(())
}
