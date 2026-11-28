//! End-to-end: the accessory against the simulated device, from the detect sequence to the
//! Wi-Fi credentials and the CarPlay start session, then the metadata subscriptions (Now
//! Playing with artwork, route guidance, calls, communications, power), over clean, lossy,
//! corrupting and byte-at-a-time transports.

use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};
use std::sync::Arc;
use std::time::{Duration, Instant};

use bytes::Bytes;
use carplay_iap2::accessory::{
    Accessory, AccessoryConfig, AccessoryEvent, AuthenticationState, IdentificationState,
    LinkProfile, ROUTE_GUIDANCE_COMPONENT_ID, StartSessionInfo, Subscriptions, VehicleInfo,
    WifiCredentials, WifiSecurity,
};
use carplay_iap2::control::carplay::{CarPlayStartSession, WirelessSessionEndpoint};
use carplay_iap2::control::identification::EngineType;
use carplay_iap2::control::ids::{identification as ident_param, msg};
use carplay_iap2::control::now_playing::StartNowPlayingUpdates;
use carplay_iap2::control::route_guidance::StartRouteGuidanceUpdates;
use carplay_iap2::control::subscription::AttributeSubscription;
use carplay_iap2::control::wifi::{AccessoryWifiConfiguration, WifiSecurityType};
use carplay_iap2::device::{
    Device, DeviceConfig, DeviceEvent, FileTransferResult, SAMPLE_ARTWORK, sample_lane_guidance,
    sample_maneuvers, sample_now_playing, sample_route_guidance,
};
use carplay_iap2::link::SyncParams;
use carplay_mfi::{Coprocessor, Error as MfiError, SoftwareCoprocessor, testing};

const DEVICE_BLUETOOTH_ID: &str = "AA:BB:CC:DD:EE:01";

fn wifi() -> WifiCredentials {
    WifiCredentials {
        ssid: "HeadUnitAP".into(),
        passphrase: "correct horse".into(),
        channel: 36,
        security: WifiSecurity::Wpa2Personal,
    }
}

fn endpoint() -> StartSessionInfo {
    StartSessionInfo {
        ip_addresses: vec![
            IpAddr::V6(Ipv6Addr::new(0xfe80, 0, 0, 0, 0x1234, 0, 0, 1)),
            IpAddr::V4(Ipv4Addr::new(192, 168, 50, 1)),
        ],
        port: 7000,
        device_id: "02:11:22:33:44:55".into(),
        public_key: vec![0xA5; 32],
        source_version: "280.33.8".into(),
        sdk_version: None,
        supports_mutual_authentication: None,
    }
}

fn config() -> AccessoryConfig {
    let mut config = AccessoryConfig::new(
        "Test Head Unit",
        "HU-1",
        "Example",
        "SN-0001",
        [0x02, 0x00, 0x00, 0xAA, 0xBB, 0xCC],
    );
    config.wifi = Some(wifi());
    config.start_session = Some(endpoint());
    config
}

fn accessory(config: AccessoryConfig, profile: LinkProfile) -> Accessory {
    accessory_with(config, profile, Arc::new(testing::coprocessor()))
}

fn accessory_with(
    config: AccessoryConfig,
    profile: LinkProfile,
    coprocessor: Arc<dyn Coprocessor>,
) -> Accessory {
    Accessory::new(config, coprocessor, profile).expect("valid configuration")
}

fn device_config() -> DeviceConfig {
    DeviceConfig {
        challenge: [0x3C; 32],
        ..DeviceConfig::default()
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Direction {
    ToDevice,
    ToAccessory,
}

/// What the simulated transport does with one chunk.
enum Fate {
    Deliver,
    Drop,
    /// Flip bits in the middle of the chunk.
    Corrupt,
}

type FateFn = Box<dyn FnMut(Direction, &[u8]) -> Fate>;

/// The two ends, a simulated clock, and a transport between them.
struct Run {
    accessory: Accessory,
    device: Device,
    now: Instant,
    byte_at_a_time: bool,
    fate: FateFn,
    accessory_events: Vec<AccessoryEvent>,
    device_events: Vec<DeviceEvent>,
}

impl Run {
    fn new(accessory: Accessory, device: DeviceConfig) -> Self {
        Self {
            accessory,
            device: Device::new(device),
            now: Instant::now(),
            byte_at_a_time: false,
            fate: Box::new(|_, _| Fate::Deliver),
            accessory_events: Vec::new(),
            device_events: Vec::new(),
        }
    }

    fn start(&mut self) {
        self.accessory.start(self.now);
        self.settle();
    }

    /// Moves bytes and fires timers until neither end has anything left to do, or two
    /// simulated minutes pass.
    fn settle(&mut self) {
        let limit = self.now + Duration::from_secs(120);
        for _ in 0..100_000 {
            let moved = self.move_bytes();
            self.accessory_events
                .extend(std::iter::from_fn(|| self.accessory.poll_event()));
            self.device_events
                .extend(std::iter::from_fn(|| self.device.poll_event()));
            if moved {
                continue;
            }
            let next = [self.accessory.poll_timeout(), self.device.poll_timeout()]
                .into_iter()
                .flatten()
                .min();
            match next {
                Some(deadline) if deadline <= limit => {
                    self.now = self.now.max(deadline);
                    self.accessory.handle_timeout(self.now);
                    self.device.handle_timeout(self.now);
                }
                _ => return,
            }
        }
        panic!("the run never settled");
    }

    fn move_bytes(&mut self) -> bool {
        let mut moved = false;
        while let Some(bytes) = self.accessory.poll_transmit(self.now) {
            moved = true;
            if let Some(bytes) = self.wire(Direction::ToDevice, &bytes) {
                for piece in self.pieces(&bytes) {
                    self.device.handle_input(piece, self.now);
                }
            }
        }
        while let Some(bytes) = self.device.poll_transmit(self.now) {
            moved = true;
            if let Some(bytes) = self.wire(Direction::ToAccessory, &bytes) {
                for piece in self.pieces(&bytes) {
                    self.accessory.handle_input(piece, self.now);
                }
            }
        }
        moved
    }

    fn wire(&mut self, direction: Direction, bytes: &[u8]) -> Option<Vec<u8>> {
        match (self.fate)(direction, bytes) {
            Fate::Deliver => Some(bytes.to_vec()),
            Fate::Drop => None,
            Fate::Corrupt => {
                let mut bytes = bytes.to_vec();
                let middle = bytes.len() / 2;
                bytes[middle] ^= 0x5A;
                Some(bytes)
            }
        }
    }

    fn pieces<'a>(&self, bytes: &'a [u8]) -> Vec<&'a [u8]> {
        if self.byte_at_a_time {
            bytes.chunks(1).collect()
        } else {
            vec![bytes]
        }
    }

    fn accessory_saw(&self, event: &AccessoryEvent) -> bool {
        self.accessory_events.contains(event)
    }

    fn count(&self, event: &AccessoryEvent) -> usize {
        self.accessory_events.iter().filter(|e| *e == event).count()
    }

    /// The artwork the accessory surfaced, in order.
    fn artwork(&self) -> Vec<(u8, Bytes)> {
        self.accessory_events
            .iter()
            .filter_map(|event| match event {
                AccessoryEvent::NowPlayingArtwork { transfer_id, data } => {
                    Some((*transfer_id, data.clone()))
                }
                _ => None,
            })
            .collect()
    }
}

/// Every run must end with verified authentication and the access point delivered, twice
/// (the answer to 0x5702 and the resend after 0x4E0E), plus the start session.
fn assert_complete(run: &Run) {
    let summary = run.device.summary();
    assert_eq!(summary.problems, Vec::<String>::new());
    assert!(summary.bootstrap_complete(), "{summary:#?}");
    assert_eq!(summary.authenticated, Some(true));
    assert_eq!(
        summary.certificate.as_deref(),
        Some(testing::CERTIFICATE_PKCS7),
        "certificate delivered verbatim"
    );
    assert_eq!(
        summary.wifi,
        Some(AccessoryWifiConfiguration {
            ssid: "HeadUnitAP".into(),
            passphrase: "correct horse".into(),
            security_type: WifiSecurityType::WpaPersonal,
            channel: Some(36),
        })
    );
    assert_eq!(summary.wifi_messages, 2);
    assert_eq!(
        summary.start_session,
        Some(CarPlayStartSession {
            wireless: Some(WirelessSessionEndpoint {
                ssid: "HeadUnitAP".into(),
                passphrase: "correct horse".into(),
                channel: Some(36),
                ip_addresses: vec!["fe80::1234:0:0:1".into(), "192.168.50.1".into()],
                security_type: None,
            }),
            port: 7000,
            device_identifier: "02:11:22:33:44:55".into(),
            public_key: "a5".repeat(32),
            source_version: "280.33.8".into(),
            sdk_version: None,
            supports_mutual_authentication: None,
        })
    );

    assert_eq!(
        run.accessory.identification_state(),
        IdentificationState::Accepted
    );
    assert_eq!(
        run.accessory.authentication_state(),
        AuthenticationState::Succeeded
    );
    for expected in [
        AccessoryEvent::IdentificationAccepted,
        AccessoryEvent::AuthenticationSucceeded,
        AccessoryEvent::WifiCredentialsRequested,
        AccessoryEvent::WirelessCarPlayAvailable(true),
        AccessoryEvent::DeviceTransportIdentifiers {
            bluetooth: Some(DEVICE_BLUETOOTH_ID.into()),
            usb: Some("00000000-0000000000000000".into()),
        },
        AccessoryEvent::DeviceName("Simulated iPhone".into()),
        AccessoryEvent::DeviceLanguage("en".into()),
        AccessoryEvent::DeviceUuid("00000000-0000-0000-0000-000000000001".into()),
        AccessoryEvent::StartSessionSent,
    ] {
        assert!(run.accessory_saw(&expected), "missing {expected:?}");
    }
    assert_eq!(run.count(&AccessoryEvent::WifiCredentialsSent), 2);
    assert_eq!(run.count(&AccessoryEvent::AuthenticationSucceeded), 1);
    // The default subscriptions, answered by the device, including the artwork transfer.
    assert!(run.accessory_saw(&AccessoryEvent::UpdatesRequested {
        messages: vec![0x5000, 0x5200, 0x4154, 0x4157, 0xAE00],
    }));
    assert_eq!(summary.artwork_result, Some(FileTransferResult::Success));
    assert_eq!(
        run.artwork(),
        [(1, Bytes::from_static(&SAMPLE_ARTWORK))],
        "artwork delivered once, intact"
    );
    assert!(
        run.accessory_events.iter().any(|e| matches!(
            e,
            AccessoryEvent::CarPlayAvailability(availability)
                if availability.wireless.as_ref().is_some_and(|w| w.available)
        )),
        "{:?}",
        run.accessory_events
    );
    let errors: Vec<_> = run
        .accessory_events
        .iter()
        .filter(|e| {
            matches!(
                e,
                AccessoryEvent::Error(_)
                    | AccessoryEvent::Unhandled(_)
                    | AccessoryEvent::LinkFailed(_)
            )
        })
        .collect();
    assert!(errors.is_empty(), "{errors:?}");
}

#[test]
fn bootstrap_identification_then_authentication() {
    let mut run = Run::new(accessory(config(), LinkProfile::Bluetooth), device_config());
    run.start();
    assert_complete(&run);
    // The current iOS order, as seen by the device.
    assert_eq!(
        run.device.summary().received,
        [
            msg::IDENTIFICATION_INFORMATION,
            msg::AUTHENTICATION_CERTIFICATE,
            msg::AUTHENTICATION_RESPONSE,
            // The subscriptions, once identification and authentication are both done.
            msg::START_NOW_PLAYING_UPDATES,
            msg::START_ROUTE_GUIDANCE_UPDATES,
            msg::START_CALL_STATE_UPDATES,
            msg::START_COMMUNICATIONS_UPDATES,
            msg::START_POWER_UPDATES,
            msg::ACCESSORY_WIFI_CONFIGURATION_INFORMATION,
            msg::ACCESSORY_WIFI_CONFIGURATION_INFORMATION,
            msg::CARPLAY_START_SESSION,
        ]
    );
    let summary = run.device.summary();
    assert_eq!(summary.identification_attempts, 1);
    assert_eq!(
        summary.accessory_link_params,
        Some(SyncParams::bluetooth_default().with_file_transfer())
    );
    assert_eq!(summary.challenge, Some([0x3C; 32]));
    assert!(matches!(
        run.accessory_events.first(),
        Some(AccessoryEvent::LinkConnected(params)) if params.max_outstanding_packets == 127
    ));
}

#[test]
fn bootstrap_authentication_then_identification() {
    let device = DeviceConfig {
        authenticate_first: true,
        ..device_config()
    };
    let mut run = Run::new(accessory(config(), LinkProfile::Bluetooth), device);
    run.start();
    assert_complete(&run);
    assert_eq!(
        run.device.summary().received[..3],
        [
            msg::AUTHENTICATION_CERTIFICATE,
            msg::AUTHENTICATION_RESPONSE,
            msg::IDENTIFICATION_INFORMATION,
        ]
    );
}

/// Deterministic pseudo-random loss: about 15% of chunks dropped and 5% corrupted, in both
/// directions. (Periodic loss is avoided on purpose: go-back-N retransmits a whole window
/// per round, so a period that divides the round length hits the same packet forever.)
fn random_loss(seed: u32) -> FateFn {
    let mut state = seed.max(1);
    Box::new(move |_, _| {
        // xorshift32
        state ^= state << 13;
        state ^= state >> 17;
        state ^= state << 5;
        match state % 100 {
            0..15 => Fate::Drop,
            15..20 => Fate::Corrupt,
            _ => Fate::Deliver,
        }
    })
}

#[test]
fn bootstrap_survives_loss_and_corruption() {
    // Several seeds, so different packets (detect sequences, SYN, the handshake ACK, data,
    // pure ACKs) get hit. Seed 21 loses one notification four rounds in a row, which used
    // to exhaust the retransmission budget of the packets queued behind it.
    let mut needed_timers = 0;
    for seed in 1..=24 {
        let mut run = Run::new(accessory(config(), LinkProfile::Bluetooth), device_config());
        let started = run.now;
        run.fate = random_loss(seed);
        run.start();
        assert_complete(&run);
        if run.now > started {
            needed_timers += 1;
        }
    }
    assert!(needed_timers > 20, "the loss pattern exercises recovery");
}

#[test]
fn bootstrap_byte_at_a_time() {
    let mut run = Run::new(accessory(config(), LinkProfile::Bluetooth), device_config());
    run.byte_at_a_time = true;
    run.start();
    assert_complete(&run);
}

#[test]
fn bootstrap_lossy_byte_at_a_time_authentication_first() {
    let device = DeviceConfig {
        authenticate_first: true,
        ..device_config()
    };
    let mut run = Run::new(accessory(config(), LinkProfile::Bluetooth), device);
    run.byte_at_a_time = true;
    run.fate = random_loss(7);
    run.start();
    assert_complete(&run);
}

#[test]
fn bootstrap_with_a_small_device_packet_limit() {
    // 128-byte packets: identification and the certificate each span several packets in
    // both directions' reassembly.
    let device = DeviceConfig {
        link_params: SyncParams {
            max_packet_len: 128,
            ..device_config().link_params
        },
        ..device_config()
    };
    let mut run = Run::new(accessory(config(), LinkProfile::Bluetooth), device);
    run.start();
    assert_complete(&run);
}

#[test]
fn bootstrap_over_the_zero_ack_tunnel_profile() {
    let mut run = Run::new(accessory(config(), LinkProfile::ZeroAck), device_config());
    run.start();
    assert_complete(&run);
    let summary = run.device.summary();
    assert_eq!(
        summary.accessory_link_params,
        Some(SyncParams::zero_ack().with_file_transfer())
    );
    assert!(run.device.link().is_zero_ack());
}

#[test]
fn rejected_identification_is_retried_without_optional_components() {
    let mut config = config();
    config.vehicle = Some(VehicleInfo {
        name: "Vehicle".into(),
        display_name: Some("Test Car".into()),
        engine_types: vec![EngineType::Electric],
    });
    config.product_plan_uid = Some("0123456789ABCDEF".into());
    let device = DeviceConfig {
        reject_params_once: vec![ident_param::PRODUCT_PLAN_UID],
        ..device_config()
    };
    let mut run = Run::new(accessory(config, LinkProfile::Bluetooth), device);
    run.start();
    assert_complete(&run);
    let summary = run.device.summary();
    assert_eq!(summary.identification_attempts, 2);
    assert_eq!(
        summary.identification_rejections,
        [vec![ident_param::PRODUCT_PLAN_UID]]
    );
    let accepted = summary.identification.as_ref().expect("identification");
    assert_eq!(accepted.product_plan_uid, None);
    assert_eq!(accepted.vehicle_information, None);
    assert!(run.accessory_saw(&AccessoryEvent::IdentificationRejected {
        rejected: vec![ident_param::PRODUCT_PLAN_UID],
        retrying: true,
    }));
    assert!(run.accessory_saw(&AccessoryEvent::IdentificationSent { reduced: true }));
}

#[test]
fn credentials_and_endpoint_can_arrive_late() {
    let mut config = config();
    config.wifi = None;
    config.start_session = None;
    let mut run = Run::new(accessory(config, LinkProfile::Bluetooth), device_config());
    run.start();
    // Stuck at the Wi-Fi request until the application provides the access point.
    let summary = run.device.summary();
    assert!(summary.identification_accepted && summary.authenticated == Some(true));
    assert_eq!(summary.wifi, None);
    assert!(run.accessory_saw(&AccessoryEvent::WifiCredentialsRequested));
    // The wireless component falls back to the default name without an SSID.
    assert_eq!(
        summary
            .identification
            .as_ref()
            .and_then(|info| info.wireless_carplay_transport.as_ref())
            .map(|w| w.name.as_str()),
        Some("WirelessCarPlayTransport")
    );

    run.accessory.set_wifi_credentials(wifi()).unwrap();
    run.settle();
    assert_eq!(run.device.summary().wifi_messages, 2);
    assert_eq!(run.device.summary().start_session, None, "endpoint unknown");

    run.accessory.set_start_session(endpoint()).unwrap();
    run.settle();
    assert_complete(&run);
}

#[test]
fn simplified_flow_can_be_switched_off() {
    let mut config = config();
    config.declare_carplay_start_session = false;
    let mut run = Run::new(accessory(config, LinkProfile::Bluetooth), device_config());
    run.start();
    let summary = run.device.summary();
    assert!(summary.bootstrap_complete());
    assert_eq!(summary.problems, Vec::<String>::new());
    assert_eq!(summary.start_session, None);
    assert!(!summary.received.contains(&msg::CARPLAY_START_SESSION));
    assert!(!run.accessory_saw(&AccessoryEvent::StartSessionSent));
}

/// Signs the SHA-256 of the challenge instead of the challenge itself.
#[derive(Debug)]
struct HashingCoprocessor(SoftwareCoprocessor);

impl Coprocessor for HashingCoprocessor {
    fn certificate(&self) -> &[u8] {
        self.0.certificate()
    }

    fn sign_digest(&self, digest: &[u8]) -> Result<Vec<u8>, MfiError> {
        self.0.sign_message(digest)
    }
}

#[test]
fn device_rejects_a_signature_over_the_hashed_challenge() {
    let coprocessor = Arc::new(HashingCoprocessor(testing::coprocessor()));
    let mut run = Run::new(
        accessory_with(config(), LinkProfile::Bluetooth, coprocessor),
        device_config(),
    );
    run.start();
    let summary = run.device.summary();
    assert_eq!(summary.authenticated, Some(false));
    assert_eq!(summary.wifi, None);
    assert!(run.accessory_saw(&AccessoryEvent::AuthenticationFailed));
    assert!(
        run.device_events
            .contains(&DeviceEvent::AuthenticationVerified(false))
    );
    assert_eq!(
        run.accessory.authentication_state(),
        AuthenticationState::Failed
    );
}

#[test]
fn metadata_reaches_the_accessory_as_events() {
    let mut run = Run::new(accessory(config(), LinkProfile::Bluetooth), device_config());
    run.start();
    assert_complete(&run);
    let summary = run.device.summary();
    assert_eq!(
        summary.now_playing_request,
        Some(StartNowPlayingUpdates::standard(true))
    );
    assert_eq!(
        summary.route_guidance_request,
        Some(StartRouteGuidanceUpdates::for_component(
            ROUTE_GUIDANCE_COMPONENT_ID
        ))
    );
    assert_eq!(
        summary.attribute_subscriptions,
        [
            AttributeSubscription::call_state(),
            AttributeSubscription::communications(),
            AttributeSubscription::power(),
        ]
    );
    assert_eq!(
        summary.updates_sent,
        [
            msg::NOW_PLAYING_UPDATE,
            msg::ROUTE_GUIDANCE_UPDATE,
            msg::ROUTE_GUIDANCE_MANEUVER_UPDATE,
            msg::ROUTE_GUIDANCE_MANEUVER_UPDATE,
            msg::LANE_GUIDANCE_INFORMATION,
            msg::CALL_STATE_UPDATE,
            msg::COMMUNICATIONS_UPDATE,
            msg::POWER_UPDATE,
        ]
    );
    assert!(
        run.device_events
            .contains(&DeviceEvent::Subscribed(msg::START_NOW_PLAYING_UPDATES))
    );

    // Every update arrives as its event, in the order sent.
    let mut now_playing = sample_now_playing();
    if let Some(item) = now_playing.media_item.as_mut() {
        item.artwork_file_transfer_identifier = Some(1);
    }
    let components = Some(vec![ROUTE_GUIDANCE_COMPONENT_ID]);
    let mut route = sample_route_guidance();
    route.component_identifiers.clone_from(&components);
    let mut maneuvers = sample_maneuvers();
    for maneuver in &mut maneuvers {
        maneuver.component_identifiers.clone_from(&components);
    }
    let mut lanes = sample_lane_guidance();
    lanes.component_identifiers.clone_from(&components);
    let config = device_config();
    let mut expected = vec![AccessoryEvent::NowPlaying(now_playing)];
    expected.push(AccessoryEvent::RouteGuidance(route));
    expected.extend(
        maneuvers
            .into_iter()
            .map(AccessoryEvent::RouteGuidanceManeuver),
    );
    expected.push(AccessoryEvent::LaneGuidance(lanes));
    expected.extend(
        config
            .call_states
            .into_iter()
            .map(AccessoryEvent::CallState),
    );
    expected.extend(
        config
            .communications
            .into_iter()
            .map(AccessoryEvent::Communications),
    );
    expected.extend(config.power.into_iter().map(AccessoryEvent::Power));
    let metadata: Vec<AccessoryEvent> = run
        .accessory_events
        .iter()
        .filter(|event| {
            matches!(
                event,
                AccessoryEvent::NowPlaying(_)
                    | AccessoryEvent::RouteGuidance(_)
                    | AccessoryEvent::RouteGuidanceManeuver(_)
                    | AccessoryEvent::LaneGuidance(_)
                    | AccessoryEvent::CallState(_)
                    | AccessoryEvent::Communications(_)
                    | AccessoryEvent::Power(_)
            )
        })
        .cloned()
        .collect();
    assert_eq!(metadata, expected);
    // The media item naming the transfer comes before the artwork itself.
    let position =
        |wanted: fn(&AccessoryEvent) -> bool| run.accessory_events.iter().position(wanted).unwrap();
    assert!(
        position(|e| matches!(e, AccessoryEvent::NowPlaying(_)))
            < position(|e| matches!(e, AccessoryEvent::NowPlayingArtwork { .. }))
    );
    assert!(
        run.device_events
            .contains(&DeviceEvent::FileTransferFinished {
                transfer_id: 1,
                result: FileTransferResult::Success,
            })
    );
}

#[test]
fn large_artwork_crosses_a_small_lossy_link() {
    let artwork: Bytes = (0..20_000u32)
        .map(|i| u8::try_from(i % 251).unwrap())
        .collect::<Vec<u8>>()
        .into();
    let device = DeviceConfig {
        artwork: Some(artwork.clone()),
        artwork_transfer_id: 0x85,
        link_params: SyncParams {
            max_packet_len: 128,
            ..device_config().link_params
        },
        ..device_config()
    };
    for (profile, lossy) in [
        (LinkProfile::Bluetooth, false),
        (LinkProfile::Bluetooth, true),
        (LinkProfile::ZeroAck, false),
    ] {
        let mut run = Run::new(accessory(config(), profile), device.clone());
        if lossy {
            run.fate = random_loss(5);
        }
        run.start();
        let summary = run.device.summary();
        assert_eq!(summary.problems, Vec::<String>::new());
        assert_eq!(summary.artwork_result, Some(FileTransferResult::Success));
        assert_eq!(run.artwork(), [(0x85, artwork.clone())], "{profile:?}");
    }
}

#[test]
fn rejected_route_guidance_component_still_connects() {
    let device = DeviceConfig {
        reject_params_once: vec![ident_param::ROUTE_GUIDANCE_DISPLAY_COMPONENT],
        ..device_config()
    };
    let mut run = Run::new(accessory(config(), LinkProfile::Bluetooth), device);
    run.start();
    let summary = run.device.summary();
    assert_eq!(summary.problems, Vec::<String>::new());
    assert!(summary.bootstrap_complete());
    assert!(summary.start_session.is_some());
    assert_eq!(summary.identification_rejections, [vec![30]]);
    let accepted = summary.identification.as_ref().expect("identification");
    assert_eq!(accepted.route_guidance_displays, []);
    assert!(
        !accepted
            .messages_sent
            .contains(&msg::START_ROUTE_GUIDANCE_UPDATES)
    );
    assert_eq!(summary.route_guidance_request, None);
    assert!(summary.now_playing_request.is_some(), "the rest is kept");
    assert_eq!(summary.artwork_result, Some(FileTransferResult::Success));
    assert!(run.accessory_saw(&AccessoryEvent::UpdatesRequested {
        messages: vec![0x5000, 0x4154, 0x4157, 0xAE00],
    }));
    assert!(
        !run.accessory_events
            .iter()
            .any(|e| matches!(e, AccessoryEvent::RouteGuidance(_)))
    );
}

#[test]
fn rejected_message_lists_still_connect_without_metadata() {
    let device = DeviceConfig {
        reject_params_once: vec![ident_param::MESSAGES_RECEIVED_FROM_DEVICE],
        ..device_config()
    };
    let mut run = Run::new(accessory(config(), LinkProfile::Bluetooth), device);
    run.start();
    let summary = run.device.summary();
    assert_eq!(summary.problems, Vec::<String>::new());
    assert!(summary.bootstrap_complete());
    assert_eq!(summary.identification_rejections, [vec![7]]);
    let accepted = summary.identification.as_ref().expect("identification");
    assert_eq!(accepted.messages_sent, [0x5703]);
    assert_eq!(accepted.route_guidance_displays, []);
    assert_eq!(run.accessory.subscriptions(), Subscriptions::NONE);
    assert_eq!(summary.now_playing_request, None);
    assert_eq!(summary.attribute_subscriptions, []);
    assert_eq!(summary.updates_sent, Vec::<u16>::new());
    assert_eq!(summary.artwork_result, None);
    assert_eq!(
        summary.start_session, None,
        "the start session pair went too"
    );
}

#[test]
fn switched_off_subscriptions_leave_the_bootstrap_as_it_was() {
    let mut config = config();
    config.subscriptions = Subscriptions::NONE;
    let mut run = Run::new(accessory(config, LinkProfile::Bluetooth), device_config());
    run.start();
    let summary = run.device.summary();
    assert_eq!(summary.problems, Vec::<String>::new());
    assert!(summary.bootstrap_complete());
    assert_eq!(
        summary.accessory_link_params,
        Some(SyncParams::bluetooth_default())
    );
    assert_eq!(
        summary.received,
        [
            msg::IDENTIFICATION_INFORMATION,
            msg::AUTHENTICATION_CERTIFICATE,
            msg::AUTHENTICATION_RESPONSE,
            msg::ACCESSORY_WIFI_CONFIGURATION_INFORMATION,
            msg::ACCESSORY_WIFI_CONFIGURATION_INFORMATION,
            msg::CARPLAY_START_SESSION,
        ]
    );
    assert_eq!(summary.updates_sent, Vec::<u16>::new());
}
