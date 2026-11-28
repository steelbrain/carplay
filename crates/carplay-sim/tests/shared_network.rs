//! Shared-network mode end to end: the simulated iPhone runs the iAP2 bootstrap against an
//! accessory configured for the host's own network (no access point of the receiver's),
//! receives that network in 0x5703 and the receiver's address in 0x4301, and opens the
//! AirPlay connection to the address and port 0x4301 named.

use std::net::{IpAddr, SocketAddr};
use std::sync::Arc;
use std::time::{Duration, Instant};

use carplay_airplay::info::{DisplayInfo, ReceiverInfo, SOURCE_VERSION, default_audio_formats};
use carplay_airplay::session::SessionEvent;
use carplay_airplay::{PairingWindow, Receiver, ReceiverServices};
use carplay_hap::{AccessoryIdentity, MemoryPairingStore};
use carplay_iap2::accessory::{Accessory, AccessoryConfig, LinkProfile, StartSessionInfo};
use carplay_iap2::control::wifi::{AccessoryWifiConfiguration, WifiSecurityType};
use carplay_iap2::device::{Device, DeviceConfig, DeviceSummary};
use carplay_iap2::shared_network::{
    HostNetwork, NetworkSecurity, SharedNetwork, SharedSettings, start_session_addresses,
};
use carplay_mfi::testing;
use carplay_sim::{ControlClient, PhoneIdentity};

const DEVICE_ID: &str = "02:00:00:00:00:01";

fn receiver_info(identity: &AccessoryIdentity) -> ReceiverInfo {
    ReceiverInfo {
        device_id: DEVICE_ID.parse().unwrap(),
        pairing_id: identity.pairing_id().to_owned(),
        public_key: identity.public_key().to_bytes(),
        name: "Sim Car".into(),
        model: "CarPlay".into(),
        manufacturer: "Test".into(),
        source_version: SOURCE_VERSION.into(),
        firmware_revision: "0.0.0".into(),
        bluetooth_address: Some("02:00:00:00:00:02".parse().unwrap()),
        display: DisplayInfo {
            uuid: "e5f7a68d-7b0f-4305-984b-974f677a150b".into(),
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
    }
}

/// Runs the accessory and the simulated device against each other in memory until the
/// device has the network and the start-session endpoint.
fn bootstrap(mut accessory: Accessory) -> DeviceSummary {
    let mut device = Device::new(DeviceConfig::default());
    let deadline = Instant::now() + Duration::from_secs(10);
    accessory.start(Instant::now());
    loop {
        let now = Instant::now();
        assert!(
            now < deadline,
            "bootstrap timed out: {:?}",
            device.summary()
        );
        let mut moved = false;
        while let Some(bytes) = accessory.poll_transmit(now) {
            moved = true;
            device.handle_input(&bytes, now);
        }
        while let Some(bytes) = device.poll_transmit(now) {
            moved = true;
            accessory.handle_input(&bytes, now);
        }
        while accessory.poll_event().is_some() {}
        while device.poll_event().is_some() {}
        let summary = device.summary();
        if summary.bootstrap_complete() && summary.start_session.is_some() {
            return summary.clone();
        }
        if !moved {
            let wake = [accessory.poll_timeout(), device.poll_timeout()]
                .into_iter()
                .flatten()
                .min()
                .unwrap_or(now + Duration::from_millis(10));
            if wake > now {
                std::thread::sleep((wake - now).min(Duration::from_millis(50)));
            }
            let now = Instant::now();
            accessory.handle_timeout(now);
            device.handle_timeout(now);
        }
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn phone_joins_the_shared_network_and_connects_to_the_advertised_address() {
    let _ = tracing_subscriber::fmt()
        .with_test_writer()
        .with_env_filter("debug")
        .try_init();
    let identity = Arc::new(AccessoryIdentity::new(
        "2B9A4C7E-1F3D-4E5A-8B6C-0D1E2F3A4B5C",
        [7u8; 32],
    ));
    let info = receiver_info(&identity);
    let (receiver, mut events) = Receiver::bind(
        ReceiverServices {
            info: info.clone(),
            identity: identity.clone(),
            store: Arc::new(MemoryPairingStore::new()),
            coprocessor: Arc::new(testing::coprocessor()),
            // The phone pairs for the first time: it was asked over Bluetooth, which the
            // pairing window let it pair over.
            pairing: PairingWindow::new(true),
        },
        0,
    )
    .expect("bind receiver");
    let port = receiver.local_addr().unwrap().port();
    let server = tokio::spawn(receiver.serve());

    // The host is on the router's WPA2 network "Home", channel 36, and NetworkManager
    // handed over its password.
    let host = HostNetwork {
        ssid: Some(b"Home".to_vec()),
        channel: Some(36),
        security: Some(NetworkSecurity::WpaPersonal),
        passphrase: Some("correct horse".into()),
    };
    let network = SharedNetwork::select(&host, &SharedSettings::default()).unwrap();
    // Loopback stands in for the host's address on that network (the real list comes from
    // `start_session_addresses`, which leaves loopback out).
    let lan: IpAddr = "192.168.1.219".parse().unwrap();
    assert_eq!(start_session_addresses([lan]), [lan]);
    let mut config = AccessoryConfig::new(
        info.name.clone(),
        info.model.clone(),
        info.manufacturer.clone(),
        DEVICE_ID,
        [2, 0, 0, 0, 0, 2],
    );
    config.wifi = Some(network.wifi_credentials());
    config.start_session = Some(StartSessionInfo {
        ip_addresses: vec![IpAddr::from([127, 0, 0, 1])],
        port,
        device_id: DEVICE_ID.into(),
        public_key: identity.public_key().to_bytes().to_vec(),
        source_version: SOURCE_VERSION.into(),
        sdk_version: None,
        supports_mutual_authentication: None,
    });
    let accessory = Accessory::new(
        config,
        Arc::new(testing::coprocessor()),
        LinkProfile::Bluetooth,
    )
    .unwrap();
    let summary = tokio::task::spawn_blocking(move || bootstrap(accessory))
        .await
        .unwrap();

    assert!(summary.problems.is_empty(), "{:?}", summary.problems);
    assert_eq!(
        summary.wifi,
        Some(AccessoryWifiConfiguration {
            ssid: "Home".into(),
            passphrase: "correct horse".into(),
            security_type: WifiSecurityType::WpaPersonal,
            channel: Some(36),
        }),
        "0x5703 names the host's network"
    );
    let start = summary.start_session.expect("0x4301");
    let wireless = start.wireless.expect("wireless group");
    assert_eq!(
        (wireless.ssid.as_str(), wireless.passphrase.as_str()),
        ("Home", "correct horse")
    );
    assert_eq!(wireless.security_type, None, "WPA2");
    let advertised_key = start.public_key.clone();

    // The phone connects where 0x4301 told it to, and finds the receiver it was told about.
    let address: IpAddr = wireless.ip_addresses[0].parse().unwrap();
    let target = SocketAddr::new(address, u16::try_from(start.port).unwrap());
    let mut client = ControlClient::connect(target).await.unwrap();
    let started = tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            if let SessionEvent::Started { peer, .. } = events.recv().await.expect("events") {
                return peer;
            }
        }
    })
    .await
    .expect("the receiver saw the connection");
    assert_eq!(started.ip(), client.local_addr().unwrap().ip());
    let paired = client
        .pair_setup(&PhoneIdentity::generate())
        .await
        .expect("pair-setup");
    let key_hex = paired.public_key.iter().fold(String::new(), |mut out, b| {
        use std::fmt::Write as _;
        let _ = write!(out, "{b:02x}");
        out
    });
    assert_eq!(key_hex, advertised_key, "the key 0x4301 carried");
    server.abort();
}
