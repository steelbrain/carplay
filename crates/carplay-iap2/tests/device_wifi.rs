//! Shared-network mode, end to end against the simulated device: the accessory asks the
//! device for its own Wi-Fi network (RequestWiFiInformation, 0x5700) and hands back what it
//! answered, or the host's network when it declines, stays silent, or identification drops
//! the request. A simulated clock drives the wait.

use std::net::{IpAddr, Ipv4Addr};
use std::sync::Arc;
use std::time::{Duration, Instant};

use carplay_iap2::accessory::{
    Accessory, AccessoryConfig, AccessoryEvent, DEVICE_WIFI_WAIT, DeviceWifiOutcome,
    DeviceWifiRequest, LinkProfile, StartSessionInfo, Subscriptions,
};
use carplay_iap2::control::ids::identification as ident_param;
use carplay_iap2::control::wifi::{
    WifiInformation, WifiInformationLayout, WifiInformationStatus, WifiSecurityType,
};
use carplay_iap2::device::{Device, DeviceConfig, DeviceSummary};
use carplay_iap2::shared_network::{HostNetwork, NetworkSecurity, Origin, SharedSettings};
use carplay_mfi::testing;

/// A TV on "Home", channel 6, that cannot read the network's password.
fn accessory() -> Accessory {
    let host = HostNetwork {
        ssid: Some(b"Home".to_vec()),
        channel: Some(6),
        security: Some(NetworkSecurity::WpaPersonal),
        passphrase: None,
    };
    let mut config = AccessoryConfig::new("TV", "TV-1", "Example", "SN-1", [2, 0, 0, 1, 2, 3]);
    config.subscriptions = Subscriptions::NONE;
    config.ask_device_for_wifi = Some(DeviceWifiRequest::new(host, SharedSettings::default()));
    config.start_session = Some(StartSessionInfo {
        ip_addresses: vec![IpAddr::V4(Ipv4Addr::new(192, 168, 1, 50))],
        port: 7000,
        device_id: "02:00:00:01:02:03".into(),
        public_key: vec![0xA5; 32],
        source_version: "280.33.8".into(),
        sdk_version: None,
        supports_mutual_authentication: None,
    });
    Accessory::new(
        config,
        Arc::new(testing::coprocessor()),
        LinkProfile::Bluetooth,
    )
    .unwrap()
}

fn device(answer: Option<WifiInformation>) -> DeviceConfig {
    DeviceConfig {
        wifi_information: answer,
        ..DeviceConfig::default()
    }
}

fn shared(layout: WifiInformationLayout) -> WifiInformation {
    WifiInformation {
        status: WifiInformationStatus::Success,
        ssid: Some("Home".into()),
        passphrase: Some("phone password".into()),
        security_type: (layout == WifiInformationLayout::SecurityFirst)
            .then_some(WifiSecurityType::WpaPersonal),
        layout: Some(layout),
    }
}

/// Runs both ends until the device has the start session, or a simulated minute passes.
/// Returns the device's summary, the accessory's events and the simulated time taken.
fn run(
    mut accessory: Accessory,
    device: DeviceConfig,
) -> (DeviceSummary, Vec<AccessoryEvent>, Duration) {
    let mut device = Device::new(device);
    let start = Instant::now();
    let mut now = start;
    let mut events = Vec::new();
    accessory.start(now);
    for _ in 0..100_000 {
        if now >= start + Duration::from_secs(60) {
            break;
        }
        let mut moved = false;
        while let Some(bytes) = accessory.poll_transmit(now) {
            moved = true;
            device.handle_input(&bytes, now);
        }
        while let Some(bytes) = device.poll_transmit(now) {
            moved = true;
            accessory.handle_input(&bytes, now);
        }
        events.extend(std::iter::from_fn(|| accessory.poll_event()));
        while device.poll_event().is_some() {}
        if device.summary().start_session.is_some() {
            break;
        }
        if !moved {
            let Some(next) = [accessory.poll_timeout(), device.poll_timeout()]
                .into_iter()
                .flatten()
                .min()
            else {
                break;
            };
            now = now.max(next);
            accessory.handle_timeout(now);
            device.handle_timeout(now);
        }
    }
    (device.summary().clone(), events, now - start)
}

fn handed_over(summary: &DeviceSummary) -> (String, String, Option<u8>) {
    let wifi = summary.wifi.clone().expect("0x5703");
    let start = summary.start_session.clone().expect("0x4301");
    let wireless = start.wireless.expect("wireless group");
    assert_eq!(
        (&wireless.ssid, &wireless.passphrase),
        (&wifi.ssid, &wifi.passphrase),
        "0x4301 matches 0x5703"
    );
    (wifi.ssid, wifi.passphrase, wifi.channel)
}

fn origins(events: &[AccessoryEvent]) -> (Origin, Origin) {
    let network = events
        .iter()
        .find_map(|event| match event {
            AccessoryEvent::SharedNetwork(Ok(network)) => Some(network),
            _ => None,
        })
        .expect("a shared network chosen");
    (network.ssid_origin, network.passphrase_origin)
}

#[test]
fn the_device_shares_its_network_in_either_layout() {
    for layout in [
        WifiInformationLayout::SsidFirst,
        WifiInformationLayout::SecurityFirst,
    ] {
        let (summary, events, took) = run(accessory(), device(Some(shared(layout))));
        assert!(summary.problems.is_empty(), "{:?}", summary.problems);
        assert_eq!(summary.wifi_information_requests, 1);
        assert_eq!(
            handed_over(&summary),
            ("Home".into(), "phone password".into(), Some(6)),
            "{layout:?}"
        );
        assert!(events.contains(&AccessoryEvent::DeviceWifiRequested));
        assert!(
            events.contains(&AccessoryEvent::DeviceWifi(DeviceWifiOutcome::Answered {
                ssid: "Home".into(),
                problem: None
            }))
        );
        assert_eq!(origins(&events), (Origin::Device, Origin::Device));
        assert!(took < DEVICE_WIFI_WAIT, "no waiting: {took:?}");
    }
}

#[test]
fn a_declining_user_gets_the_hosts_network_without_a_password() {
    let declined = WifiInformation::status_only(WifiInformationStatus::UserDeclined);
    let (summary, events, took) = run(accessory(), device(Some(declined)));
    assert!(summary.problems.is_empty(), "{:?}", summary.problems);
    assert_eq!(
        handed_over(&summary),
        ("Home".into(), String::new(), Some(6))
    );
    assert!(events.contains(&AccessoryEvent::DeviceWifi(DeviceWifiOutcome::Declined)));
    assert_eq!(origins(&events), (Origin::Host, Origin::Unknown));
    assert!(took < DEVICE_WIFI_WAIT, "no waiting: {took:?}");
}

#[test]
fn a_silent_device_gets_the_hosts_network_after_the_wait() {
    let (summary, events, took) = run(accessory(), device(None));
    assert!(summary.problems.is_empty(), "{:?}", summary.problems);
    assert_eq!(summary.wifi_information_requests, 1);
    assert_eq!(
        handed_over(&summary),
        ("Home".into(), String::new(), Some(6))
    );
    assert!(events.contains(&AccessoryEvent::DeviceWifi(DeviceWifiOutcome::TimedOut)));
    assert!(took >= DEVICE_WIFI_WAIT, "waited: {took:?}");
}

#[test]
fn a_rejected_identification_retries_without_the_request() {
    let rejecting = DeviceConfig {
        reject_params_once: vec![ident_param::MESSAGES_SENT_BY_ACCESSORY],
        ..device(Some(shared(WifiInformationLayout::SsidFirst)))
    };
    let (summary, events, _) = run(accessory(), rejecting);
    assert!(summary.problems.is_empty(), "{:?}", summary.problems);
    assert_eq!(summary.identification_attempts, 2);
    let retry = summary.identification.as_ref().unwrap();
    assert!(!retry.messages_sent.contains(&0x5700));
    assert!(!retry.messages_received.contains(&0x5701));
    assert_eq!(summary.wifi_information_requests, 0, "never asked");
    // The retry also drops 0x4300/0x4301, so only 0x5703 comes.
    assert!(summary.start_session.is_none());
    let wifi = summary.wifi.clone().expect("0x5703");
    assert_eq!((wifi.ssid.as_str(), wifi.passphrase.as_str()), ("Home", ""));
    assert!(!events.contains(&AccessoryEvent::DeviceWifiRequested));
}
