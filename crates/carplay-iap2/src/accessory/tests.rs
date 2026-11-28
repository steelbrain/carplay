use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};

use carplay_mfi::testing;
use p256::ecdsa::Signature;
use p256::ecdsa::signature::hazmat::PrehashVerifier;

use super::*;
use crate::control::Param;
use crate::control::calls::CallStatus;
use crate::control::identification::EngineType;
use crate::control::now_playing::{MediaItemAttributes, PlaybackAttributes, PlaybackStatus};
use crate::control::route_guidance::{LaneInformation, ManeuverType, RouteGuidanceState};
use crate::file_transfer::{Datagram, DatagramKind, Setup};
use crate::link::{
    Control, FILE_TRANSFER_SESSION_ID, LinkConfig, Packet, SessionDescriptor, SessionType,
};

const MAC: [u8; 6] = [0xB8, 0x27, 0xEB, 0x01, 0x02, 0x03];

fn config() -> AccessoryConfig {
    AccessoryConfig::new("Test Head Unit", "HU-1", "Example", "SN-0001", MAC)
}

fn wifi() -> WifiCredentials {
    WifiCredentials {
        ssid: "CarAP".into(),
        passphrase: "secret12".into(),
        channel: 36,
        security: WifiSecurity::Wpa2Personal,
    }
}

fn endpoint() -> StartSessionInfo {
    StartSessionInfo {
        ip_addresses: vec![
            IpAddr::V6(Ipv6Addr::new(0xfe80, 0, 0, 0, 0, 0, 0, 1)),
            IpAddr::V4(Ipv4Addr::new(192, 168, 50, 1)),
        ],
        port: 7000,
        device_id: "AA:BB:CC:DD:EE:FF".into(),
        public_key: vec![0x01, 0xAB],
        source_version: "280.33.8".into(),
        sdk_version: None,
        supports_mutual_authentication: None,
    }
}

/// An accessory connected to a bare device-role link, with control messages decoded on
/// the device side.
struct Harness {
    accessory: Accessory,
    device: Link,
    reassembler: Reassembler,
    /// Datagrams the accessory sent on the file transfer session.
    file_transfer: Vec<Datagram>,
    now: Instant,
}

impl Harness {
    fn new(config: AccessoryConfig) -> Self {
        Self::with_device_limits(config, u16::MAX)
    }

    fn with_device_limits(config: AccessoryConfig, max_packet_len: u16) -> Self {
        let coprocessor: Arc<dyn Coprocessor> = Arc::new(testing::coprocessor());
        let accessory =
            Accessory::with_initial_seq(config, coprocessor, LinkProfile::Bluetooth, 0x40).unwrap();
        let device = Link::new(LinkConfig::device(
            SyncParams {
                max_outstanding_packets: 127,
                max_packet_len,
                ..SyncParams::bluetooth_default()
            },
            0x90,
        ));
        let mut harness = Self {
            accessory,
            device,
            reassembler: Reassembler::new(),
            file_transfer: Vec::new(),
            now: Instant::now(),
        };
        harness.accessory.start(harness.now);
        harness.pump();
        assert_eq!(harness.accessory.link_state(), LinkState::Connected);
        assert!(matches!(
            harness.events().as_slice(),
            [AccessoryEvent::LinkConnected(_)]
        ));
        harness
    }

    fn pump(&mut self) {
        loop {
            let mut moved = false;
            while let Some(bytes) = self.accessory.poll_transmit(self.now) {
                moved = true;
                self.device.handle_input(&bytes, self.now);
            }
            while let Some(bytes) = self.device.poll_transmit(self.now) {
                moved = true;
                self.accessory.handle_input(&bytes, self.now);
            }
            if !moved {
                return;
            }
        }
    }

    /// Sends a control message from the device and returns what the accessory answered.
    fn exchange(&mut self, message: &Message) -> Vec<Message> {
        self.device
            .send(CONTROL_SESSION_ID, message.encode().unwrap())
            .unwrap();
        self.pump();
        self.received()
    }

    /// Control messages the accessory sent since the last call.
    fn received(&mut self) -> Vec<Message> {
        self.pump();
        while let Some(event) = self.device.poll_event() {
            if let LinkEvent::Data {
                session_id,
                payload,
            } = event
            {
                if session_id == FILE_TRANSFER_SESSION_ID {
                    self.file_transfer.push(Datagram::decode(&payload).unwrap());
                } else {
                    assert_eq!(session_id, CONTROL_SESSION_ID);
                    self.reassembler.push(&payload);
                }
            }
        }
        std::iter::from_fn(|| self.reassembler.next_message())
            .map(Result::unwrap)
            .collect()
    }

    fn events(&mut self) -> Vec<AccessoryEvent> {
        std::iter::from_fn(|| self.accessory.poll_event()).collect()
    }

    /// Sends a file transfer datagram from the device and returns the accessory's replies
    /// on that session.
    fn transfer(&mut self, datagram: &Datagram) -> Vec<Datagram> {
        self.device
            .send(FILE_TRANSFER_SESSION_ID, datagram.encode())
            .unwrap();
        assert_eq!(self.received(), none(), "nothing on the control session");
        std::mem::take(&mut self.file_transfer)
    }

    /// Identification accepted, then authentication succeeded; returns what the accessory
    /// sent after the second.
    fn identify_and_authenticate(&mut self) -> Vec<Message> {
        self.exchange(&empty(msg::START_IDENTIFICATION));
        assert_eq!(self.exchange(&empty(msg::IDENTIFICATION_ACCEPTED)), none());
        let sent = self.exchange(&empty(msg::AUTHENTICATION_SUCCEEDED));
        self.events();
        sent
    }
}

/// No messages, for comparisons.
fn none() -> Vec<Message> {
    Vec::new()
}

fn empty(id: u16) -> Message {
    Message::new(id, vec![])
}

fn only(messages: Vec<Message>) -> Message {
    match <[Message; 1]>::try_from(messages) {
        Ok([message]) => message,
        Err(messages) => panic!("expected one message, got {messages:?}"),
    }
}

#[test]
fn identification_follows_the_suggested_defaults() {
    let mut config = config();
    config.wifi = Some(wifi());
    // The bootstrap alone; the metadata additions are checked below.
    config.subscriptions = Subscriptions::NONE;
    let mut h = Harness::new(config);
    let message = only(h.exchange(&empty(msg::START_IDENTIFICATION)));
    assert_eq!(message.id, msg::IDENTIFICATION_INFORMATION);
    let ids: Vec<u16> = message.params.iter().map(|p| p.id).collect();
    assert_eq!(ids, [0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 12, 13, 17, 24]);
    // Message lists, byte for byte: sent [5703, 4301], received
    // [5702, 4E0D, 4E0E, 4300, 4E09, 4E0A, 4E0B, 4E0C].
    let sent = message
        .require(ident_param::MESSAGES_SENT_BY_ACCESSORY)
        .unwrap();
    assert_eq!(sent.data.as_ref(), [0x57, 0x03, 0x43, 0x01]);
    let received = message
        .require(ident_param::MESSAGES_RECEIVED_FROM_DEVICE)
        .unwrap();
    assert_eq!(
        received.data.as_ref(),
        hex::decode("57024e0d4e0e43004e094e0a4e0b4e0c").unwrap()
    );
    let info = IdentificationInformation::from_message(&message).unwrap();
    assert_eq!(info.name, "Test Head Unit");
    assert_eq!(
        info.power_providing_capability,
        PowerProvidingCapability::None
    );
    assert_eq!(info.maximum_current_drawn_ma, 0);
    assert_eq!(info.current_language, "en");
    assert_eq!(info.supported_languages, ["en"]);
    assert_eq!(
        info.bluetooth_transport,
        Some(BluetoothTransportComponent {
            identifier: 0,
            name: "Bluetooth".into(),
            supports_iap2: true,
            mac_address: MAC,
        })
    );
    assert_eq!(
        info.wireless_carplay_transport,
        Some(WirelessCarPlayTransportComponent {
            identifier: 1,
            name: "CarAP".into(),
            supports_iap2: true,
            supports_carplay: true,
        })
    );
    assert_eq!(
        message
            .require(ident_param::BLUETOOTH_TRANSPORT_COMPONENT)
            .unwrap()
            .data
            .as_ref(),
        hex::decode("000600000000000e0001426c7565746f6f74680000040002000a0003b827eb010203")
            .unwrap()
    );
    assert_eq!(info.vehicle_information, None);
    assert_eq!(info.product_plan_uid, None);
    assert_eq!(
        h.events(),
        [AccessoryEvent::IdentificationSent { reduced: false }]
    );
    assert_eq!(
        h.accessory.identification_state(),
        IdentificationState::Sent
    );

    h.exchange(&empty(msg::IDENTIFICATION_ACCEPTED));
    assert_eq!(h.events(), [AccessoryEvent::IdentificationAccepted]);
    assert_eq!(
        h.accessory.identification_state(),
        IdentificationState::Accepted
    );
}

#[test]
fn wireless_component_name_falls_back_without_ssid() {
    let mut h = Harness::new(config());
    let info = IdentificationInformation::from_message(&only(
        h.exchange(&empty(msg::START_IDENTIFICATION)),
    ))
    .unwrap();
    assert_eq!(
        info.wireless_carplay_transport.map(|w| w.name),
        Some(DEFAULT_WIRELESS_COMPONENT_NAME.to_owned())
    );
}

#[test]
fn optional_components_are_sent_when_configured() {
    let mut config = config();
    config.vehicle = Some(VehicleInfo {
        name: "Vehicle".into(),
        display_name: Some("My Car".into()),
        engine_types: vec![EngineType::Electric],
    });
    config.product_plan_uid = Some("0123456789ABCDEF".into());
    let mut h = Harness::new(config);
    let message = only(h.exchange(&empty(msg::START_IDENTIFICATION)));
    let ids: Vec<u16> = message.params.iter().map(|p| p.id).collect();
    assert_eq!(
        ids,
        [0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 12, 13, 17, 20, 24, 30, 34]
    );
    let info = IdentificationInformation::from_message(&message).unwrap();
    assert_eq!(
        info.vehicle_information
            .map(|v| (v.identifier, v.engine_types)),
        Some((2, vec![EngineType::Electric]))
    );
    assert_eq!(info.product_plan_uid.as_deref(), Some("0123456789ABCDEF"));
}

#[test]
fn start_session_pair_can_be_left_undeclared() {
    let mut config = config();
    config.declare_carplay_start_session = false;
    config.subscriptions = Subscriptions::NONE;
    config.wifi = Some(wifi());
    config.start_session = Some(endpoint());
    let mut h = Harness::new(config);
    let info = IdentificationInformation::from_message(&only(
        h.exchange(&empty(msg::START_IDENTIFICATION)),
    ))
    .unwrap();
    assert_eq!(info.messages_sent, [0x5703]);
    assert_eq!(
        info.messages_received,
        [0x5702, 0x4E0D, 0x4E0E, 0x4E09, 0x4E0A, 0x4E0B, 0x4E0C]
    );
    h.events();
    // A CarPlayAvailability that arrives anyway is surfaced but not answered.
    let availability = CarPlayAvailability {
        wired: None,
        wireless: None,
        theme_assets_available: None,
    };
    assert!(
        h.exchange(&availability.to_message().unwrap()).is_empty(),
        "no 0x4301"
    );
    assert_eq!(
        h.events(),
        [AccessoryEvent::CarPlayAvailability(availability)]
    );
}

#[test]
fn certificate_is_verbatim_and_challenge_is_signed_as_is() {
    let mut h = Harness::new(config());
    let certificate = only(h.exchange(&empty(msg::REQUEST_AUTHENTICATION_CERTIFICATE)));
    assert_eq!(
        AuthenticationCertificate::from_message(&certificate)
            .unwrap()
            .certificate
            .as_ref(),
        testing::CERTIFICATE_PKCS7
    );
    let challenge = [0x5Au8; 32];
    let response = only(
        h.exchange(
            &AuthenticationChallenge {
                challenge: Bytes::copy_from_slice(&challenge),
            }
            .to_message(),
        ),
    );
    let signature = AuthenticationResponse::from_message(&response)
        .unwrap()
        .response;
    assert_eq!(signature.len(), 64, "raw r || s");
    let signature = Signature::from_slice(&signature).unwrap();
    testing::identity()
        .verifying_key()
        .verify_prehash(&challenge, &signature)
        .expect("signature over the challenge itself");
    assert!(h.events().is_empty(), "no verdict yet");

    h.exchange(&empty(msg::AUTHENTICATION_SUCCEEDED));
    assert_eq!(h.events(), [AccessoryEvent::AuthenticationSucceeded]);
    assert_eq!(
        h.accessory.authentication_state(),
        AuthenticationState::Succeeded
    );
    h.exchange(&empty(msg::AUTHENTICATION_FAILED));
    assert_eq!(h.events(), [AccessoryEvent::AuthenticationFailed]);
}

#[test]
fn unsignable_challenge_is_reported() {
    let mut h = Harness::new(config());
    let answer = h.exchange(
        &AuthenticationChallenge {
            challenge: Bytes::from(vec![0u8; 20]),
        }
        .to_message(),
    );
    assert!(answer.is_empty(), "{answer:?}");
    assert!(matches!(
        h.events().as_slice(),
        [AccessoryEvent::Error(ProtocolError::Signing(_))]
    ));
}

#[test]
fn wifi_is_sent_on_request_and_once_more_after_transport_ids() {
    let mut config = config();
    config.wifi = Some(wifi());
    let mut h = Harness::new(config);
    let answer = only(h.exchange(&empty(
        msg::REQUEST_ACCESSORY_WIFI_CONFIGURATION_INFORMATION,
    )));
    assert_eq!(
        answer.encode().unwrap().as_ref(),
        hex::decode(concat!(
            "404000275703",
            "000a00014361724150",
            "00",
            "000d00027365637265743132",
            "00",
            "0005000302",
            "0005000424",
        ))
        .unwrap()
    );
    assert_eq!(
        h.events(),
        [
            AccessoryEvent::WifiCredentialsRequested,
            AccessoryEvent::WifiCredentialsSent
        ]
    );
    let ids = DeviceTransportIdentifiers {
        bluetooth: Some("AA:BB:CC:DD:EE:01".into()),
        usb: Some("00000000-0000000000000000".into()),
    };
    let resent = only(h.exchange(&ids.to_message()));
    assert_eq!(resent, answer);
    assert_eq!(
        h.events(),
        [
            AccessoryEvent::DeviceTransportIdentifiers {
                bluetooth: ids.bluetooth.clone(),
                usb: ids.usb.clone(),
            },
            AccessoryEvent::WifiCredentialsSent
        ]
    );
    assert!(h.exchange(&ids.to_message()).is_empty(), "only once");
}

#[test]
fn wifi_request_waits_for_credentials() {
    let mut h = Harness::new(config());
    let request = empty(msg::REQUEST_ACCESSORY_WIFI_CONFIGURATION_INFORMATION);
    assert_eq!(h.exchange(&request), none());
    assert_eq!(h.events(), [AccessoryEvent::WifiCredentialsRequested]);
    h.accessory.set_wifi_credentials(wifi()).unwrap();
    let answer = only(h.received());
    assert_eq!(
        AccessoryWifiConfiguration::from_message(&answer).unwrap(),
        AccessoryWifiConfiguration {
            ssid: "CarAP".into(),
            passphrase: "secret12".into(),
            security_type: WifiSecurityType::WpaPersonal,
            channel: Some(36),
        }
    );
    assert_eq!(h.events(), [AccessoryEvent::WifiCredentialsSent]);
}

fn availability() -> CarPlayAvailability {
    CarPlayAvailability {
        wired: Some(crate::control::carplay::TransportAvailability {
            available: false,
            transport_identifier: None,
        }),
        wireless: Some(crate::control::carplay::TransportAvailability {
            available: true,
            transport_identifier: Some("AA:BB:CC:DD:EE:01".into()),
        }),
        theme_assets_available: None,
    }
}

#[test]
fn carplay_availability_is_answered_with_the_endpoint() {
    let mut config = config();
    config.wifi = Some(WifiCredentials {
        security: WifiSecurity::Wpa3Transition,
        ..wifi()
    });
    config.start_session = Some(endpoint());
    let mut h = Harness::new(config);
    let answer = only(h.exchange(&availability().to_message().unwrap()));
    assert_eq!(
        CarPlayStartSession::from_message(&answer).unwrap(),
        CarPlayStartSession {
            wireless: Some(WirelessSessionEndpoint {
                ssid: "CarAP".into(),
                passphrase: "secret12".into(),
                channel: Some(36),
                ip_addresses: vec!["fe80::1".into(), "192.168.50.1".into()],
                security_type: Some(3),
            }),
            port: 7000,
            device_identifier: "AA:BB:CC:DD:EE:FF".into(),
            public_key: "01ab".into(),
            source_version: "280.33.8".into(),
            sdk_version: None,
            supports_mutual_authentication: None,
        }
    );
    assert_eq!(
        h.events(),
        [
            AccessoryEvent::CarPlayAvailability(availability()),
            AccessoryEvent::StartSessionSent
        ]
    );
}

#[test]
fn carplay_availability_waits_for_the_endpoint() {
    let mut h = Harness::new(config());
    assert_eq!(h.exchange(&availability().to_message().unwrap()), none());
    h.events();
    h.accessory.set_start_session(endpoint()).unwrap();
    assert!(h.received().is_empty(), "still needs the access point");
    h.accessory.set_wifi_credentials(wifi()).unwrap();
    let answer = only(h.received());
    assert_eq!(answer.id, msg::CARPLAY_START_SESSION);
    assert_eq!(h.events(), [AccessoryEvent::StartSessionSent]);
    // Updating the endpoint later does not send it again unasked.
    h.accessory.set_start_session(endpoint()).unwrap();
    assert_eq!(h.received(), none());
}

#[test]
fn device_notifications_become_events() {
    let mut h = Harness::new(config());
    let time = DeviceTimeUpdate {
        seconds: Some(1_700_000_000),
        time_zone_offset_minutes: Some(-300),
        daylight_saving_offset_minutes: Some(60),
    };
    for message in [
        WirelessCarPlayUpdate { available: true }.to_message(),
        WirelessCarPlayUpdate { available: false }.to_message(),
        DeviceInformationUpdate {
            name: "Phone".into(),
        }
        .to_message(),
        DeviceLanguageUpdate {
            language: "de".into(),
        }
        .to_message(),
        time.to_message(),
        DeviceUuidUpdate { uuid: "U".into() }.to_message(),
    ] {
        assert_eq!(h.exchange(&message), none());
    }
    assert_eq!(
        h.events(),
        [
            AccessoryEvent::WirelessCarPlayAvailable(true),
            AccessoryEvent::WirelessCarPlayAvailable(false),
            AccessoryEvent::DeviceName("Phone".into()),
            AccessoryEvent::DeviceLanguage("de".into()),
            AccessoryEvent::DeviceTime(time),
            AccessoryEvent::DeviceUuid("U".into()),
        ]
    );
}

fn rejection(ids: &[u16]) -> Message {
    IdentificationRejected {
        rejected: ids.to_vec(),
    }
    .to_message()
}

#[test]
fn rejection_retries_once_without_optional_components() {
    let mut config = config();
    config.vehicle = Some(VehicleInfo {
        name: "Vehicle".into(),
        display_name: None,
        engine_types: vec![EngineType::Gasoline],
    });
    config.product_plan_uid = Some("0123456789ABCDEF".into());
    let mut h = Harness::new(config);
    h.exchange(&empty(msg::START_IDENTIFICATION));
    h.events();
    let retry = only(h.exchange(&rejection(&[ident_param::PRODUCT_PLAN_UID])));
    let info = IdentificationInformation::from_message(&retry).unwrap();
    assert_eq!(info.vehicle_information, None);
    assert_eq!(info.product_plan_uid, None);
    assert!(
        info.messages_sent.contains(&msg::CARPLAY_START_SESSION),
        "message lists unchanged"
    );
    assert_eq!(
        h.events(),
        [
            AccessoryEvent::IdentificationRejected {
                rejected: vec![34],
                retrying: true
            },
            AccessoryEvent::IdentificationSent { reduced: true }
        ]
    );
    // A second rejection is final.
    assert_eq!(h.exchange(&rejection(&[0])), none());
    assert_eq!(
        h.events(),
        [AccessoryEvent::IdentificationRejected {
            rejected: vec![0],
            retrying: false
        }]
    );
    assert_eq!(
        h.accessory.identification_state(),
        IdentificationState::Rejected
    );
}

#[test]
fn rejected_message_lists_drop_the_start_session_pair() {
    let mut h = Harness::new(config());
    h.exchange(&empty(msg::START_IDENTIFICATION));
    let retry = only(h.exchange(&rejection(&[6, 7])));
    let info = IdentificationInformation::from_message(&retry).unwrap();
    assert_eq!(info.messages_sent, [0x5703]);
    assert_eq!(
        info.messages_received,
        [0x5702, 0x4E0D, 0x4E0E, 0x4E09, 0x4E0A, 0x4E0B, 0x4E0C],
        "no metadata either"
    );
    assert_eq!(info.route_guidance_displays, []);
    assert!(!h.accessory.declares_start_session());
    assert_eq!(h.accessory.subscriptions(), Subscriptions::NONE);
    // Accepted on the retry: nothing to subscribe to.
    assert_eq!(h.exchange(&empty(msg::IDENTIFICATION_ACCEPTED)), none());
    assert_eq!(h.exchange(&empty(msg::AUTHENTICATION_SUCCEEDED)), none());
    assert!(
        !h.events()
            .iter()
            .any(|event| matches!(event, AccessoryEvent::UpdatesRequested { .. }))
    );
}

#[test]
fn identification_declares_the_metadata_subscriptions() {
    let mut config = config();
    config.wifi = Some(wifi());
    let mut h = Harness::new(config);
    assert_eq!(h.accessory.subscriptions(), Subscriptions::ALL);
    let message = only(h.exchange(&empty(msg::START_IDENTIFICATION)));
    let ids: Vec<u16> = message.params.iter().map(|p| p.id).collect();
    assert_eq!(ids, [0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 12, 13, 17, 24, 30]);
    // Sent: 5703, 4301, then the Start/Stop pairs for Now Playing, route guidance, call
    // state, communications and power. Received: the bootstrap list, then 5001, 5201,
    // 5202, 5204, 4155, 4158, AE01.
    assert_eq!(
        message
            .require(ident_param::MESSAGES_SENT_BY_ACCESSORY)
            .unwrap()
            .data
            .as_ref(),
        hex::decode("5703430150005002520052034154415641574159ae00ae02").unwrap()
    );
    assert_eq!(
        message
            .require(ident_param::MESSAGES_RECEIVED_FROM_DEVICE)
            .unwrap()
            .data
            .as_ref(),
        hex::decode(concat!(
            "57024e0d4e0e43004e094e0a4e0b4e0c",
            "500152015202520441554158ae01",
        ))
        .unwrap()
    );
    // Route guidance display component 3 "RouteGuidance" with its limits.
    assert_eq!(
        message
            .require(ident_param::ROUTE_GUIDANCE_DISPLAY_COMPONENT)
            .unwrap()
            .data
            .as_ref(),
        hex::decode(concat!(
            "000600000003",                         // 0 identifier 3
            "00120001526f75746547756964616e636500", // 1 name
            "000600020080",                         // 2 road name 128
            "000600030080",                         // 3 destination 128
            "000600040080",                         // 4 after-maneuver road 128
            "000600050080",                         // 5 maneuver description 128
            "000600060032",                         // 6 maneuvers 50
            "000600070080",                         // 7 lane description 128
            "000600080032",                         // 8 lane entries 50
        ))
        .unwrap()
    );
    let info = IdentificationInformation::from_message(&message).unwrap();
    assert_eq!(info.route_guidance_displays.len(), 1);
    assert_eq!(
        info.route_guidance_displays[0].identifier,
        ROUTE_GUIDANCE_COMPONENT_ID
    );
    // The file transfer session for artwork is declared next to the control session.
    assert_eq!(
        h.device.peer_params().map(|params| params.sessions.clone()),
        Some(vec![
            SessionDescriptor {
                id: CONTROL_SESSION_ID,
                kind: SessionType::Control,
                version: 1,
            },
            SessionDescriptor {
                id: FILE_TRANSFER_SESSION_ID,
                kind: SessionType::FileTransfer,
                version: 2,
            },
        ])
    );
}

fn now_playing_start(artwork: bool) -> Message {
    StartNowPlayingUpdates::standard(artwork)
        .to_message()
        .unwrap()
}

#[test]
fn subscriptions_follow_identification_and_authentication() {
    let mut h = Harness::new(config());
    assert_eq!(h.exchange(&empty(msg::START_IDENTIFICATION)).len(), 1);
    assert_eq!(
        h.exchange(&empty(msg::IDENTIFICATION_ACCEPTED)),
        none(),
        "authentication still pending"
    );
    h.events();
    let sent = h.exchange(&empty(msg::AUTHENTICATION_SUCCEEDED));
    let ids: Vec<u16> = sent.iter().map(|m| m.id).collect();
    assert_eq!(ids, [0x5000, 0x5200, 0x4154, 0x4157, 0xAE00]);
    assert_eq!(sent[0], now_playing_start(true));
    assert_eq!(
        sent[1].encode().unwrap().as_ref(),
        hex::decode("4040001c520000060000000300040001000400020004000300040004").unwrap()
    );
    assert_eq!(
        AttributeSubscription::from_message(&sent[2]),
        AttributeSubscription::call_state()
    );
    assert_eq!(
        sent[4].encode().unwrap().as_ref(),
        hex::decode("4040001eae00000400000004000100040002000400040004000500040006").unwrap()
    );
    assert_eq!(
        h.events(),
        [
            AccessoryEvent::AuthenticationSucceeded,
            AccessoryEvent::UpdatesRequested {
                messages: vec![0x5000, 0x5200, 0x4154, 0x4157, 0xAE00]
            }
        ]
    );
    // Once per session.
    assert_eq!(h.exchange(&empty(msg::AUTHENTICATION_SUCCEEDED)), none());
}

#[test]
fn route_guidance_is_requested_again_until_the_phone_sends_some() {
    let mut h = Harness::new(config());
    let start = h.identify_and_authenticate();
    assert!(
        start
            .iter()
            .any(|m| m.id == msg::START_ROUTE_GUIDANCE_UPDATES)
    );
    let resends_at = |h: &mut Harness, after: Duration| {
        h.now += after;
        h.accessory.handle_timeout(h.now);
        h.received()
            .iter()
            .filter(|m| m.id == msg::START_ROUTE_GUIDANCE_UPDATES)
            .count()
    };
    // Nothing before the first gap, then one resend per gap: five fast ones, then slow.
    assert_eq!(resends_at(&mut h, Duration::from_millis(1900)), 0);
    for _ in 0..ROUTE_GUIDANCE_FAST_RESENDS {
        assert_eq!(resends_at(&mut h, ROUTE_GUIDANCE_RESEND_FAST), 1);
    }
    assert_eq!(resends_at(&mut h, ROUTE_GUIDANCE_RESEND_FAST), 0);
    assert_eq!(
        h.accessory.poll_timeout().map(|at| at > h.now),
        Some(true),
        "the slow resend is still pending"
    );
    assert_eq!(resends_at(&mut h, ROUTE_GUIDANCE_RESEND_SLOW), 1);
    // The phone answers: no more resends.
    let update = RouteGuidanceUpdate {
        state: Some(RouteGuidanceState::NoRoute),
        ..RouteGuidanceUpdate::default()
    };
    h.exchange(&update.to_message().unwrap());
    assert_eq!(resends_at(&mut h, ROUTE_GUIDANCE_RESEND_SLOW * 2), 0);
}

/// Lane guidance (0x5204) is route guidance too: it shows the subscription took.
#[test]
fn lane_guidance_alone_ends_the_route_guidance_resends() {
    let mut h = Harness::new(config());
    h.identify_and_authenticate();
    let lanes = LaneGuidanceInformation {
        index: Some(0),
        ..LaneGuidanceInformation::default()
    };
    let message = lanes.to_message().unwrap();
    assert_eq!(
        message.encode().unwrap().as_ref(),
        hex::decode(concat!("4040000c5204", "000600010000")).unwrap(),
        "header, then index 0"
    );
    assert_eq!(h.exchange(&message), none());
    for _ in 0..=ROUTE_GUIDANCE_FAST_RESENDS {
        h.now += ROUTE_GUIDANCE_RESEND_SLOW;
        h.accessory.handle_timeout(h.now);
        assert_eq!(h.received(), none(), "0x5200 sent again");
    }
}

#[test]
fn subscriptions_also_follow_authentication_then_identification() {
    let mut h = Harness::new(config());
    assert_eq!(h.exchange(&empty(msg::AUTHENTICATION_SUCCEEDED)), none());
    h.exchange(&empty(msg::START_IDENTIFICATION));
    let sent = h.exchange(&empty(msg::IDENTIFICATION_ACCEPTED));
    assert_eq!(sent.len(), 5);
    assert_eq!(sent[0].id, msg::START_NOW_PLAYING_UPDATES);
}

#[test]
fn subscriptions_can_be_switched_off() {
    let mut config = config();
    config.subscriptions = Subscriptions {
        now_playing_artwork: false,
        route_guidance: false,
        power: false,
        ..Subscriptions::ALL
    };
    let mut h = Harness::new(config);
    assert_eq!(
        h.device
            .peer_params()
            .and_then(SyncParams::file_transfer_session),
        None,
        "no artwork, no file transfer session"
    );
    let info = IdentificationInformation::from_message(&only(
        h.exchange(&empty(msg::START_IDENTIFICATION)),
    ))
    .unwrap();
    assert_eq!(
        info.messages_sent,
        [
            0x5703, 0x4301, 0x5000, 0x5002, 0x4154, 0x4156, 0x4157, 0x4159
        ]
    );
    assert_eq!(info.route_guidance_displays, []);
    h.events();
    assert_eq!(h.exchange(&empty(msg::IDENTIFICATION_ACCEPTED)), none());
    let sent = h.exchange(&empty(msg::AUTHENTICATION_SUCCEEDED));
    let ids: Vec<u16> = sent.iter().map(|m| m.id).collect();
    assert_eq!(ids, [0x5000, 0x4154, 0x4157]);
    assert_eq!(sent[0], now_playing_start(false), "without attribute 26");

    let mut config = self::config();
    config.subscriptions = Subscriptions::NONE;
    let mut h = Harness::new(config);
    assert_eq!(h.identify_and_authenticate(), none());
}

#[test]
fn rejected_route_guidance_component_drops_route_guidance_only() {
    let mut h = Harness::new(config());
    h.exchange(&empty(msg::START_IDENTIFICATION));
    let retry = only(h.exchange(&rejection(&[ident_param::ROUTE_GUIDANCE_DISPLAY_COMPONENT])));
    let info = IdentificationInformation::from_message(&retry).unwrap();
    assert_eq!(info.route_guidance_displays, []);
    assert!(
        !info
            .messages_sent
            .contains(&msg::START_ROUTE_GUIDANCE_UPDATES)
    );
    assert!(!info.messages_received.contains(&msg::ROUTE_GUIDANCE_UPDATE));
    assert!(info.messages_sent.contains(&msg::START_NOW_PLAYING_UPDATES));
    assert!(info.messages_sent.contains(&msg::CARPLAY_START_SESSION));
    assert!(!h.accessory.subscriptions().route_guidance);
    assert_eq!(
        h.events(),
        [
            AccessoryEvent::IdentificationSent { reduced: false },
            AccessoryEvent::IdentificationRejected {
                rejected: vec![30],
                retrying: true
            },
            AccessoryEvent::IdentificationSent { reduced: true }
        ]
    );
    assert_eq!(h.exchange(&empty(msg::IDENTIFICATION_ACCEPTED)), none());
    let sent = h.exchange(&empty(msg::AUTHENTICATION_SUCCEEDED));
    let ids: Vec<u16> = sent.iter().map(|m| m.id).collect();
    assert_eq!(ids, [0x5000, 0x4154, 0x4157, 0xAE00]);
}

#[test]
fn metadata_updates_become_events() {
    let mut h = Harness::new(config());
    h.identify_and_authenticate();
    let now_playing = NowPlayingUpdate {
        media_item: Some(MediaItemAttributes {
            title: Some("Song".into()),
            artwork_file_transfer_identifier: Some(7),
            ..MediaItemAttributes::default()
        }),
        playback: Some(PlaybackAttributes {
            status: Some(PlaybackStatus::Paused),
            ..PlaybackAttributes::default()
        }),
        other: Vec::new(),
    };
    let route = RouteGuidanceUpdate {
        component_identifiers: Some(vec![ROUTE_GUIDANCE_COMPONENT_ID]),
        state: Some(RouteGuidanceState::Active),
        ..RouteGuidanceUpdate::default()
    };
    let maneuver = RouteGuidanceManeuverUpdate {
        index: Some(0),
        maneuver_type: Some(ManeuverType::RoundaboutExit(2)),
        ..RouteGuidanceManeuverUpdate::default()
    };
    let lanes = LaneGuidanceInformation {
        index: Some(0),
        lanes: vec![LaneInformation {
            position: Some(0),
            ..LaneInformation::default()
        }],
        ..LaneGuidanceInformation::default()
    };
    let call = CallStateUpdate {
        status: Some(CallStatus::Active),
        call_uuid: Some("C".into()),
        ..CallStateUpdate::default()
    };
    let communications = CommunicationsUpdate {
        signal_strength: Some(3),
        ..CommunicationsUpdate::default()
    };
    let power = PowerUpdate {
        battery_charge_level: Some(50),
        ..PowerUpdate::default()
    };
    for message in [
        now_playing.to_message(),
        route.to_message(),
        maneuver.to_message(),
        lanes.to_message(),
        call.to_message(),
        communications.to_message(),
        power.to_message(),
    ] {
        assert_eq!(h.exchange(&message.unwrap()), none());
    }
    assert_eq!(
        h.events(),
        [
            AccessoryEvent::NowPlaying(now_playing),
            AccessoryEvent::RouteGuidance(route),
            AccessoryEvent::RouteGuidanceManeuver(maneuver),
            AccessoryEvent::LaneGuidance(lanes),
            AccessoryEvent::CallState(call),
            AccessoryEvent::Communications(communications),
            AccessoryEvent::Power(power),
        ]
    );
    // An update of the wrong shape is kept as unknown parameters, not an error.
    let odd = Message::new(msg::NOW_PLAYING_UPDATE, vec![Param::u8(9, 1)]);
    assert_eq!(h.exchange(&odd), none());
    assert!(matches!(
        h.events().as_slice(),
        [AccessoryEvent::NowPlaying(update)] if update.other.len() == 1
    ));
}

#[test]
fn artwork_arrives_on_the_file_transfer_session() {
    let mut h = Harness::new(config());
    h.identify_and_authenticate();
    let artwork = Bytes::from((0..=255u8).cycle().take(1000).collect::<Vec<u8>>());
    let setup = Setup {
        file_size: 1000,
        file_type: Some(FileType::NowPlayingArtwork),
        setup_data: Bytes::new(),
    };
    assert_eq!(
        h.transfer(&setup.to_datagram(7)),
        [Datagram::control(7, DatagramKind::Start)]
    );
    let chunks = file_transfer::data_datagrams(7, &artwork, 400);
    assert_eq!(chunks.len(), 3);
    for chunk in &chunks[..2] {
        assert_eq!(h.transfer(chunk), []);
    }
    assert_eq!(h.events(), []);
    assert_eq!(
        h.transfer(&chunks[2]),
        [Datagram::control(7, DatagramKind::Success)]
    );
    assert_eq!(
        h.events(),
        [AccessoryEvent::NowPlayingArtwork {
            transfer_id: 7,
            data: artwork
        }]
    );

    // Another file type is passed on as such.
    let setup = Setup {
        file_type: Some(FileType::CallStateUpdateVCard),
        file_size: 3,
        setup_data: Bytes::new(),
    };
    h.transfer(&setup.to_datagram(8));
    let vcard = Bytes::from_static(b"BEG");
    h.transfer(&file_transfer::data_datagrams(8, &vcard, 400)[0]);
    assert_eq!(
        h.events(),
        [AccessoryEvent::FileReceived {
            transfer_id: 8,
            file_type: Some(FileType::CallStateUpdateVCard),
            data: vcard
        }]
    );
}

#[test]
fn failed_and_cancelled_transfers_are_reported() {
    let mut h = Harness::new(config());
    let setup = Setup {
        file_size: 10,
        file_type: Some(FileType::NowPlayingArtwork),
        setup_data: Bytes::new(),
    };
    h.transfer(&setup.to_datagram(1));
    let short = Datagram {
        transfer_id: 1,
        kind: DatagramKind::FirstAndOnlyData,
        payload: Bytes::from_static(b"four"),
    };
    assert_eq!(
        h.transfer(&short),
        [Datagram::control(1, DatagramKind::Failure)]
    );
    assert_eq!(
        h.events(),
        [AccessoryEvent::FileTransferFailed {
            transfer_id: 1,
            reason: TransferFailure::SizeMismatch {
                declared: 10,
                received: 4
            }
        }]
    );
    h.transfer(&setup.to_datagram(2));
    assert_eq!(h.transfer(&Datagram::control(2, DatagramKind::Cancel)), []);
    assert_eq!(
        h.events(),
        [AccessoryEvent::FileTransferCancelled { transfer_id: 2 }]
    );
}

#[test]
fn rejection_with_nothing_to_drop_is_final() {
    let mut h = Harness::new(config());
    h.exchange(&empty(msg::START_IDENTIFICATION));
    h.events();
    assert_eq!(h.exchange(&rejection(&[12])), none());
    assert_eq!(
        h.events(),
        [AccessoryEvent::IdentificationRejected {
            rejected: vec![12],
            retrying: false
        }]
    );
}

#[test]
fn unknown_and_malformed_messages_are_surfaced() {
    let mut h = Harness::new(config());
    let unknown = Message::new(0xEA00, vec![Param::u8(0, 1)]);
    assert_eq!(h.exchange(&unknown), none());
    assert_eq!(h.exchange(&empty(msg::WIRELESS_CARPLAY_UPDATE)), none());
    assert_eq!(
        h.events(),
        [
            AccessoryEvent::Unhandled(unknown),
            AccessoryEvent::Error(ProtocolError::Malformed {
                id: msg::WIRELESS_CARPLAY_UPDATE,
                source: MessageError::MissingParam {
                    message: msg::WIRELESS_CARPLAY_UPDATE,
                    param: 0
                }
            })
        ]
    );
    // Garbage on the control session does not wedge it.
    h.device
        .send(
            CONTROL_SESSION_ID,
            Bytes::from_static(&[0x40, 0x40, 0x00, 0x08, 0xAB, 0xCD, 1, 2]),
        )
        .unwrap();
    assert_eq!(
        only(h.exchange(&empty(msg::START_IDENTIFICATION))).id,
        msg::IDENTIFICATION_INFORMATION
    );
    assert!(matches!(
        h.events().first(),
        Some(AccessoryEvent::Error(ProtocolError::Unparsable(_)))
    ));
}

#[test]
fn large_messages_are_split_to_the_device_limit() {
    // A 128-byte packet limit (as one shipping accessory uses) forces the certificate
    // and identification across many packets.
    let mut h = Harness::with_device_limits(config(), 128);
    assert_eq!(h.accessory.link.max_payload_len(), 118);
    let certificate = only(h.exchange(&empty(msg::REQUEST_AUTHENTICATION_CERTIFICATE)));
    assert!(testing::CERTIFICATE_PKCS7.len() > 118);
    assert_eq!(
        AuthenticationCertificate::from_message(&certificate)
            .unwrap()
            .certificate
            .as_ref(),
        testing::CERTIFICATE_PKCS7
    );
    let identification = only(h.exchange(&empty(msg::START_IDENTIFICATION)));
    assert!(identification.encode().unwrap().len() > 118);
    assert!(IdentificationInformation::from_message(&identification).is_ok());
}

#[test]
fn peer_reset_starts_the_session_over() {
    let mut h = Harness::new(config());
    h.exchange(&empty(msg::START_IDENTIFICATION));
    h.exchange(&empty(msg::IDENTIFICATION_ACCEPTED));
    h.events();
    let rst = Packet {
        control: Control::RST,
        seq: 0,
        ack: 0,
        session_id: 0,
        payload: Bytes::new(),
    };
    h.accessory.handle_input(&rst.encode().unwrap(), h.now);
    h.pump();
    let events = h.events();
    assert_eq!(events.first(), Some(&AccessoryEvent::LinkReset));
    assert!(
        matches!(events.last(), Some(AccessoryEvent::LinkConnected(_))),
        "{events:?}"
    );
    assert_eq!(
        h.accessory.identification_state(),
        IdentificationState::NotStarted
    );
}

/// Requests from the old link that come in the same read as the device's reset belong to
/// the link the device gave up: their answers (here the certificate and the access point,
/// before the new link has identified or authenticated anything) must not go out, unasked,
/// on the new one.
#[test]
fn requests_read_together_with_a_reset_are_not_answered_on_the_new_link() {
    let mut config = config();
    config.wifi = Some(wifi());
    let mut h = Harness::new(config);
    let mut read = Vec::new();
    for id in [
        msg::REQUEST_AUTHENTICATION_CERTIFICATE,
        msg::REQUEST_ACCESSORY_WIFI_CONFIGURATION_INFORMATION,
    ] {
        h.device
            .send(CONTROL_SESSION_ID, empty(id).encode().unwrap())
            .unwrap();
        read.extend_from_slice(&h.device.poll_transmit(h.now).unwrap());
    }
    let rst = Packet {
        control: Control::RST,
        seq: 0,
        ack: 0,
        session_id: 0,
        payload: Bytes::new(),
    };
    read.extend_from_slice(&rst.encode().unwrap());
    h.accessory.handle_input(&read, h.now);
    h.pump();
    assert_eq!(h.accessory.link_state(), LinkState::Connected);
    assert_eq!(h.received(), none(), "nothing until the new link asks");
    let events = h.events();
    assert_eq!(
        events.first(),
        Some(&AccessoryEvent::LinkReset),
        "{events:?}"
    );
    // The new link's own requests are answered.
    let certificate = only(h.exchange(&empty(msg::REQUEST_AUTHENTICATION_CERTIFICATE)));
    assert_eq!(certificate.id, msg::AUTHENTICATION_CERTIFICATE);
}

#[test]
fn invalid_configuration_is_refused() {
    let coprocessor: Arc<dyn Coprocessor> = Arc::new(testing::coprocessor());
    let mut bad = config();
    bad.name = "a\0b".into();
    assert_eq!(
        Accessory::new(bad, coprocessor.clone(), LinkProfile::Bluetooth).unwrap_err(),
        ConfigError::InteriorNul("name")
    );
    let mut bad = config();
    bad.supported_languages.clear();
    assert_eq!(
        Accessory::new(bad, coprocessor.clone(), LinkProfile::Bluetooth).unwrap_err(),
        ConfigError::NoSupportedLanguage
    );
    let mut accessory = Accessory::new(config(), coprocessor, LinkProfile::Bluetooth).unwrap();
    let long = WifiCredentials {
        ssid: "x".repeat(33),
        ..wifi()
    };
    assert_eq!(
        accessory.set_wifi_credentials(long),
        Err(ConfigError::SsidLength(33))
    );
    let keyless = StartSessionInfo {
        public_key: Vec::new(),
        ..endpoint()
    };
    assert_eq!(
        accessory.set_start_session(keyless),
        Err(ConfigError::EmptyPublicKey)
    );
}

#[test]
fn debug_output_hides_the_passphrase() {
    let mut config = config();
    config.wifi = Some(wifi());
    let coprocessor: Arc<dyn Coprocessor> = Arc::new(testing::coprocessor());
    let accessory = Accessory::new(config, coprocessor, LinkProfile::Bluetooth).unwrap();
    assert!(!format!("{accessory:?}").contains("secret12"));
    let rendered = format!("{:?}", accessory.config());
    assert!(rendered.contains("CarAP") && !rendered.contains("secret12"));
}

/// Shared-network mode: the accessory hands over the host's own WPA2 network (no access
/// point of its own) and the host interface's addresses.
#[test]
fn shared_network_is_handed_over_byte_for_byte() {
    use crate::shared_network::{
        HostNetwork, NetworkSecurity, SharedNetwork, SharedSettings, start_session_addresses,
    };
    let host = HostNetwork {
        ssid: Some(b"Home".to_vec()),
        channel: Some(149),
        security: Some(NetworkSecurity::WpaPersonal),
        passphrase: Some("correct horse".into()),
    };
    let network = SharedNetwork::select(&host, &SharedSettings::default()).unwrap();
    let mut config = config();
    config.wifi = Some(network.wifi_credentials());
    config.start_session = Some(StartSessionInfo {
        ip_addresses: start_session_addresses([
            IpAddr::V6(Ipv6Addr::new(
                0xfe80, 0, 0, 0, 0x1c2b, 0x3aff, 0xfe4d, 0x5e6f,
            )),
            IpAddr::V4(Ipv4Addr::new(192, 168, 1, 219)),
        ]),
        ..endpoint()
    });
    let mut h = Harness::new(config);

    let wifi = only(h.exchange(&empty(
        msg::REQUEST_ACCESSORY_WIFI_CONFIGURATION_INFORMATION,
    )));
    assert_eq!(
        wifi.encode().unwrap().as_ref(),
        hex::decode(concat!(
            "4040002b5703",                         // header, length 43
            "00090001486f6d6500",                   // 1 SSID "Home"
            "00120002636f727265637420686f72736500", // 2 passphrase "correct horse"
            "0005000302",                           // 3 security: WPA/WPA2 Personal
            "0005000495",                           // 4 channel 149 (the host's)
        ))
        .unwrap(),
        "no BSSID"
    );

    let start = only(h.exchange(&availability().to_message().unwrap()));
    assert_eq!(
        start.encode().unwrap().as_ref(),
        hex::decode(concat!(
            "4040008e4301",                         // header, length 142
            "00540001",                             // 1 wireless group
            "00090000486f6d6500",                   //   SSID "Home"
            "00120001636f727265637420686f72736500", //   passphrase
            "0005000295",                           //   channel 149
            "001200033139322e3136382e312e32313900", //   "192.168.1.219"
            "001e0003",                             //   "fe80::1c2b:3aff:fe4d:5e6f"
            "666538303a3a316332623a336166663a666534643a3565366600",
            "0008000200001b58", // 2 port 7000 (no security: WPA2)
            "0016000341413a42423a43433a44443a45453a464600", // 3 device id
            "000900043031616200", // 4 public key "01ab"
            "000d00053238302e33332e3800", // 5 source version
        ))
        .unwrap()
    );
}

/// The caller chose to go on without the password (an Android TV that cannot read it):
/// 0x5703 and 0x4301 carry the SSID and an empty passphrase parameter (just the NUL).
#[test]
fn shared_network_with_an_unknown_passphrase() {
    use crate::shared_network::{HostNetwork, NetworkSecurity, SharedNetwork, SharedSettings};
    let host = HostNetwork {
        ssid: Some(b"Home".to_vec()),
        channel: Some(6),
        security: Some(NetworkSecurity::WpaPersonal),
        passphrase: None,
    };
    let settings = SharedSettings {
        allow_unknown_passphrase: true,
        ..SharedSettings::default()
    };
    let network = SharedNetwork::select(&host, &settings).unwrap();
    let mut config = config();
    config.wifi = Some(network.wifi_credentials());
    config.start_session = Some(StartSessionInfo {
        ip_addresses: vec![IpAddr::V4(Ipv4Addr::new(192, 168, 1, 219))],
        ..endpoint()
    });
    let mut h = Harness::new(config);
    let wifi = only(h.exchange(&empty(
        msg::REQUEST_ACCESSORY_WIFI_CONFIGURATION_INFORMATION,
    )));
    assert_eq!(
        wifi.encode().unwrap().as_ref(),
        hex::decode(concat!(
            "4040001e5703",       // header, length 30
            "00090001486f6d6500", // 1 SSID "Home"
            "0005000200",         // 2 passphrase: empty
            "0005000302",         // 3 security: WPA/WPA2 Personal
            "0005000406",         // 4 channel 6
        ))
        .unwrap()
    );
    let start = only(h.exchange(&availability().to_message().unwrap()));
    assert_eq!(
        start.encode().unwrap().as_ref(),
        hex::decode(concat!(
            "404000634301",                                 // header, length 99
            "00290001",                                     // 1 wireless group, 41
            "00090000486f6d6500",                           //   SSID "Home"
            "0005000100",                                   //   passphrase: empty
            "0005000206",                                   //   channel 6
            "001200033139322e3136382e312e32313900",         //   "192.168.1.219"
            "0008000200001b58",                             // 2 port 7000
            "0016000341413a42423a43433a44443a45453a464600", // 3 device id
            "000900043031616200",                           // 4 public key "01ab"
            "000d00053238302e33332e3800",                   // 5 source version
        ))
        .unwrap()
    );
}

/// A host on Ethernet: SSID and passphrase from the settings, channel 0. A WPA2/WPA3
/// network keeps its security in 0x4301.
#[test]
fn shared_network_from_settings_and_transition_mode() {
    use crate::shared_network::{HostNetwork, NetworkSecurity, SharedNetwork, SharedSettings};
    let settings = SharedSettings {
        ssid: Some("Home".into()),
        passphrase: Some("correct horse".into()),
        ..SharedSettings::default()
    };
    let ethernet = SharedNetwork::select(&HostNetwork::default(), &settings).unwrap();
    let mut wired = config();
    wired.wifi = Some(ethernet.wifi_credentials());
    let mut h = Harness::new(wired);
    let wifi = only(h.exchange(&empty(
        msg::REQUEST_ACCESSORY_WIFI_CONFIGURATION_INFORMATION,
    )));
    assert_eq!(
        wifi.encode().unwrap().as_ref(),
        hex::decode(concat!(
            "4040002b5703",
            "00090001486f6d6500",
            "00120002636f727265637420686f72736500",
            "0005000302",
            "0005000400", // channel 0: not known on Ethernet
        ))
        .unwrap()
    );

    let transition = HostNetwork {
        ssid: Some(b"Home".to_vec()),
        channel: Some(6),
        security: Some(NetworkSecurity::Wpa3Transition),
        passphrase: Some("correct horse".into()),
    };
    let network = SharedNetwork::select(&transition, &SharedSettings::default()).unwrap();
    let mut config = config();
    config.wifi = Some(network.wifi_credentials());
    config.start_session = Some(endpoint());
    let mut h = Harness::new(config);
    let request = empty(msg::REQUEST_ACCESSORY_WIFI_CONFIGURATION_INFORMATION);
    let wifi = AccessoryWifiConfiguration::from_message(&only(h.exchange(&request))).unwrap();
    assert_eq!(
        (wifi.security_type, wifi.channel),
        (WifiSecurityType::WpaPersonal, Some(6)),
        "0x5703 always says 2"
    );
    let answer = only(h.exchange(&availability().to_message().unwrap()));
    let start = CarPlayStartSession::from_message(&answer).unwrap();
    assert_eq!(start.wireless.unwrap().security_type, Some(3));
}

/// Shared-network mode on a TV that knows its network's name and channel but not its
/// password; the accessory asks the device (0x5700).
fn asking_config() -> AccessoryConfig {
    use crate::shared_network::{HostNetwork, NetworkSecurity, SharedSettings};
    let host = HostNetwork {
        ssid: Some(b"Home".to_vec()),
        channel: Some(6),
        security: Some(NetworkSecurity::WpaPersonal),
        passphrase: None,
    };
    let mut config = config();
    config.subscriptions = Subscriptions::NONE;
    config.ask_device_for_wifi = Some(DeviceWifiRequest::new(host, SharedSettings::default()));
    config.start_session = Some(StartSessionInfo {
        ip_addresses: vec![IpAddr::V4(Ipv4Addr::new(192, 168, 1, 219))],
        ..endpoint()
    });
    config
}

fn device_answer(ssid: &str, passphrase: &str) -> Message {
    use crate::control::wifi::{WifiInformationLayout, WifiInformationStatus};
    WifiInformation {
        status: WifiInformationStatus::Success,
        ssid: Some(ssid.into()),
        passphrase: Some(passphrase.into()),
        security_type: None,
        layout: Some(WifiInformationLayout::SsidFirst),
    }
    .to_message()
}

/// 0x5703 for "Home" on channel 6 with an empty passphrase: what the host alone knows.
const HOME_WITHOUT_PASSPHRASE: &str = concat!(
    "4040001e5703",       // header, length 30
    "00090001486f6d6500", // 1 SSID "Home"
    "0005000200",         // 2 passphrase: not known
    "0005000302",         // 3 security: WPA/WPA2 Personal
    "0005000406",         // 4 channel 6
);

/// 0x5703 for "Home" on channel 6 with the password the device gave.
const HOME_FROM_THE_DEVICE: &str = concat!(
    "4040002c5703",                           // header, length 44
    "00090001486f6d6500",                     // 1 SSID "Home"
    "0013000270686f6e652070617373776f726400", // 2 passphrase "phone password"
    "0005000302",                             // 3 security: WPA/WPA2 Personal
    "0005000406",                             // 4 channel 6
);

fn encoded(message: &Message) -> Vec<u8> {
    message.encode().unwrap().to_vec()
}

#[test]
fn asking_the_device_declares_the_pair_and_sends_the_request() {
    let mut h = Harness::new(asking_config());
    let identification = only(h.exchange(&empty(msg::START_IDENTIFICATION)));
    // Sent [5703, 5700, 4301]; received [5702, 5701, 4E0D, 4E0E, 4300, 4E09..4E0C].
    assert_eq!(
        identification
            .require(ident_param::MESSAGES_SENT_BY_ACCESSORY)
            .unwrap()
            .data
            .as_ref(),
        [0x57, 0x03, 0x57, 0x00, 0x43, 0x01]
    );
    assert_eq!(
        identification
            .require(ident_param::MESSAGES_RECEIVED_FROM_DEVICE)
            .unwrap()
            .data
            .as_ref(),
        hex::decode("57025701 4e0d4e0e 4300 4e094e0a4e0b4e0c".replace(' ', "")).unwrap()
    );
    assert_eq!(h.exchange(&empty(msg::IDENTIFICATION_ACCEPTED)), none());
    // 0x5700 once both identification and authentication are through.
    let request = only(h.exchange(&empty(msg::AUTHENTICATION_SUCCEEDED)));
    assert_eq!(encoded(&request), hex::decode("404000065700").unwrap());
    assert!(h.events().contains(&AccessoryEvent::DeviceWifiRequested));
    assert!(h.accessory.poll_timeout() <= Some(h.now + DEVICE_WIFI_WAIT));
}

#[test]
fn the_devices_answer_is_handed_back_byte_for_byte() {
    use crate::shared_network::Origin;
    let mut h = Harness::new(asking_config());
    assert_eq!(h.identify_and_authenticate().len(), 1, "0x5700");
    // The device asks for the network before answering: the answer waits.
    assert_eq!(
        h.exchange(&empty(
            msg::REQUEST_ACCESSORY_WIFI_CONFIGURATION_INFORMATION
        )),
        none()
    );
    assert_eq!(h.exchange(&availability().to_message().unwrap()), none());
    h.events();
    let answers = h.exchange(&device_answer("Home", "phone password"));
    assert_eq!(answers.len(), 2, "0x5703, then the waiting 0x4301");
    assert_eq!(
        encoded(&answers[0]),
        hex::decode(HOME_FROM_THE_DEVICE).unwrap()
    );
    let start = CarPlayStartSession::from_message(&answers[1]).unwrap();
    let wireless = start.wireless.unwrap();
    assert_eq!(
        (wireless.ssid.as_str(), wireless.passphrase.as_str()),
        ("Home", "phone password")
    );
    let events = h.events();
    assert_eq!(
        events[0],
        AccessoryEvent::DeviceWifi(DeviceWifiOutcome::Answered {
            ssid: "Home".into(),
            problem: None
        })
    );
    let AccessoryEvent::SharedNetwork(Ok(network)) = &events[1] else {
        panic!("{events:?}");
    };
    assert_eq!(
        (network.ssid_origin, network.passphrase_origin),
        (Origin::Device, Origin::Device)
    );
    assert!(events.contains(&AccessoryEvent::WifiCredentialsSent));
    assert!(events.contains(&AccessoryEvent::StartSessionSent));
    assert_eq!(h.accessory.poll_timeout(), h.accessory.link.poll_timeout());
}

#[test]
fn a_refusal_hands_over_the_hosts_network() {
    use crate::control::wifi::WifiInformationStatus;
    use crate::shared_network::Origin;
    let mut h = Harness::new(asking_config());
    h.identify_and_authenticate();
    h.exchange(&empty(
        msg::REQUEST_ACCESSORY_WIFI_CONFIGURATION_INFORMATION,
    ));
    h.events();
    let declined = WifiInformation::status_only(WifiInformationStatus::UserDeclined);
    let wifi = only(h.exchange(&declined.to_message()));
    assert_eq!(
        encoded(&wifi),
        hex::decode(HOME_WITHOUT_PASSPHRASE).unwrap()
    );
    let events = h.events();
    assert_eq!(
        events[0],
        AccessoryEvent::DeviceWifi(DeviceWifiOutcome::Declined)
    );
    let AccessoryEvent::SharedNetwork(Ok(network)) = &events[1] else {
        panic!("{events:?}");
    };
    assert_eq!(
        (network.ssid_origin, network.passphrase_origin),
        (Origin::Host, Origin::Unknown)
    );
}

#[test]
fn silence_times_out_and_a_late_answer_still_counts() {
    let mut h = Harness::new(asking_config());
    h.identify_and_authenticate();
    assert_eq!(
        h.exchange(&empty(
            msg::REQUEST_ACCESSORY_WIFI_CONFIGURATION_INFORMATION
        )),
        none()
    );
    let asked = h.now;
    h.now = asked + Duration::from_millis(4999);
    h.accessory.handle_timeout(h.now);
    assert_eq!(h.received(), none(), "still waiting");
    h.now = asked + DEVICE_WIFI_WAIT;
    h.accessory.handle_timeout(h.now);
    let wifi = only(h.received());
    assert_eq!(
        encoded(&wifi),
        hex::decode(HOME_WITHOUT_PASSPHRASE).unwrap()
    );
    assert!(
        h.events()
            .contains(&AccessoryEvent::DeviceWifi(DeviceWifiOutcome::TimedOut))
    );
    // The user allowed it after all: the network goes out again with the password.
    let again = only(h.exchange(&device_answer("Home", "phone password")));
    assert_eq!(encoded(&again), hex::decode(HOME_FROM_THE_DEVICE).unwrap());
    // The same answer once more changes nothing.
    assert_eq!(h.exchange(&device_answer("Home", "phone password")), none());
    // 0x4301 uses the device's network from now on.
    let start = only(h.exchange(&availability().to_message().unwrap()));
    let start = CarPlayStartSession::from_message(&start).unwrap();
    assert_eq!(start.wireless.unwrap().passphrase, "phone password");
}

#[test]
fn a_network_that_does_not_qualify_is_not_used() {
    use crate::control::wifi::{WifiInformationLayout, WifiInformationStatus};
    use crate::shared_network::SharedNetworkError;
    let mut h = Harness::new(asking_config());
    h.identify_and_authenticate();
    h.exchange(&empty(
        msg::REQUEST_ACCESSORY_WIFI_CONFIGURATION_INFORMATION,
    ));
    h.events();
    // An open network, in the security-first layout.
    let open = WifiInformation {
        status: WifiInformationStatus::Success,
        ssid: Some("Cafe".into()),
        passphrase: None,
        security_type: Some(WifiSecurityType::None),
        layout: Some(WifiInformationLayout::SecurityFirst),
    };
    let wifi = only(h.exchange(&open.to_message()));
    assert_eq!(
        encoded(&wifi),
        hex::decode(HOME_WITHOUT_PASSPHRASE).unwrap()
    );
    assert_eq!(
        h.events()[0],
        AccessoryEvent::DeviceWifi(DeviceWifiOutcome::Answered {
            ssid: "Cafe".into(),
            problem: Some(SharedNetworkError::Open("Cafe".into()))
        })
    );
}

#[test]
fn a_malformed_answer_counts_as_none() {
    let mut h = Harness::new(asking_config());
    h.identify_and_authenticate();
    h.exchange(&empty(
        msg::REQUEST_ACCESSORY_WIFI_CONFIGURATION_INFORMATION,
    ));
    h.events();
    let no_status = Message::new(
        msg::WIFI_INFORMATION,
        vec![Param::utf8(1, "Home"), Param::utf8(2, "phone password")],
    );
    let wifi = only(h.exchange(&no_status));
    assert_eq!(
        encoded(&wifi),
        hex::decode(HOME_WITHOUT_PASSPHRASE).unwrap()
    );
    let events = h.events();
    assert_eq!(
        events[0],
        AccessoryEvent::DeviceWifi(DeviceWifiOutcome::Unavailable)
    );
    assert!(
        events
            .iter()
            .any(|event| matches!(event, AccessoryEvent::Error(ProtocolError::Malformed { id, .. }) if *id == msg::WIFI_INFORMATION)),
        "{events:?}"
    );
}

#[test]
fn rejected_message_lists_drop_the_request() {
    use crate::control::identification::IdentificationRejected;
    let mut h = Harness::new(asking_config());
    h.exchange(&empty(msg::START_IDENTIFICATION));
    let retry = only(
        h.exchange(
            &IdentificationRejected {
                rejected: vec![ident_param::MESSAGES_SENT_BY_ACCESSORY],
            }
            .to_message(),
        ),
    );
    assert!(!h.accessory.asks_device_for_wifi());
    // Sent [5703]; received [5702, 4E0D, 4E0E, 4E09..4E0C].
    assert_eq!(
        retry
            .require(ident_param::MESSAGES_SENT_BY_ACCESSORY)
            .unwrap()
            .data
            .as_ref(),
        [0x57, 0x03]
    );
    assert_eq!(
        retry
            .require(ident_param::MESSAGES_RECEIVED_FROM_DEVICE)
            .unwrap()
            .data
            .as_ref(),
        hex::decode("57024e0d4e0e4e094e0a4e0b4e0c").unwrap()
    );
    assert_eq!(h.exchange(&empty(msg::IDENTIFICATION_ACCEPTED)), none());
    assert_eq!(
        h.exchange(&empty(msg::AUTHENTICATION_SUCCEEDED)),
        none(),
        "no 0x5700"
    );
    // The host's network goes out at once.
    let wifi = only(h.exchange(&empty(
        msg::REQUEST_ACCESSORY_WIFI_CONFIGURATION_INFORMATION,
    )));
    assert_eq!(
        encoded(&wifi),
        hex::decode(HOME_WITHOUT_PASSPHRASE).unwrap()
    );
    assert!(!h.events().contains(&AccessoryEvent::DeviceWifiRequested));
}

#[test]
fn without_a_network_the_configured_one_is_used() {
    use crate::control::wifi::WifiInformationStatus;
    use crate::shared_network::{HostNetwork, SharedNetworkError, SharedSettings};
    // Ethernet, nothing set, the device declines: nothing qualifies.
    let mut config = asking_config();
    config.ask_device_for_wifi = Some(DeviceWifiRequest::new(
        HostNetwork::default(),
        SharedSettings::default(),
    ));
    let mut h = Harness::new(config.clone());
    h.identify_and_authenticate();
    h.exchange(&empty(
        msg::REQUEST_ACCESSORY_WIFI_CONFIGURATION_INFORMATION,
    ));
    h.events();
    let declined = WifiInformation::status_only(WifiInformationStatus::UserDeclined).to_message();
    assert_eq!(h.exchange(&declined), none(), "0x5702 stays unanswered");
    assert!(h.events().contains(&AccessoryEvent::SharedNetwork(Err(
        SharedNetworkError::NoSsid
    ))));
    // With a network in the configuration, that one goes out.
    config.wifi = Some(wifi());
    let mut h = Harness::new(config);
    h.identify_and_authenticate();
    h.exchange(&empty(
        msg::REQUEST_ACCESSORY_WIFI_CONFIGURATION_INFORMATION,
    ));
    let sent = only(h.exchange(&declined));
    let sent = AccessoryWifiConfiguration::from_message(&sent).unwrap();
    assert_eq!(sent.ssid, "CarAP");
}

/// Ethernet with nothing set: the wait runs out with no network to hand over, so 0x5702 and
/// 0x4300 stay unanswered. The user then allows sharing on the iPhone: its network answers
/// both.
#[test]
fn a_late_answer_answers_the_requests_left_waiting() {
    use crate::shared_network::{HostNetwork, SharedNetworkError, SharedSettings};
    let mut config = asking_config();
    config.ask_device_for_wifi = Some(DeviceWifiRequest::new(
        HostNetwork::default(),
        SharedSettings::default(),
    ));
    let mut h = Harness::new(config);
    h.identify_and_authenticate();
    let request = empty(msg::REQUEST_ACCESSORY_WIFI_CONFIGURATION_INFORMATION);
    assert_eq!(h.exchange(&request), none());
    assert_eq!(h.exchange(&availability().to_message().unwrap()), none());
    h.now += DEVICE_WIFI_WAIT;
    h.accessory.handle_timeout(h.now);
    assert_eq!(h.received(), none(), "nothing qualifies");
    assert!(h.events().contains(&AccessoryEvent::SharedNetwork(Err(
        SharedNetworkError::NoSsid
    ))));
    let answers = h.exchange(&device_answer("Home", "phone password"));
    assert_eq!(
        answers.iter().map(|m| m.id).collect::<Vec<_>>(),
        [
            msg::ACCESSORY_WIFI_CONFIGURATION_INFORMATION,
            msg::CARPLAY_START_SESSION
        ]
    );
    let wifi = AccessoryWifiConfiguration::from_message(&answers[0]).unwrap();
    assert_eq!(
        (wifi.ssid.as_str(), wifi.passphrase.as_str(), wifi.channel),
        ("Home", "phone password", Some(0))
    );
    let start = CarPlayStartSession::from_message(&answers[1]).unwrap();
    assert_eq!(start.wireless.unwrap().passphrase, "phone password");
    let events = h.events();
    assert!(events.contains(&AccessoryEvent::WifiCredentialsSent));
    assert!(events.contains(&AccessoryEvent::StartSessionSent));
    // Answered once: the same answer again sends nothing.
    assert_eq!(h.exchange(&device_answer("Home", "phone password")), none());
}

/// "Home" on channel 6 with the password the user typed on the receiver.
fn typed() -> WifiCredentials {
    WifiCredentials {
        ssid: "Home".into(),
        passphrase: "typed password".into(),
        channel: 6,
        security: WifiSecurity::Wpa2Personal,
    }
}

/// 0x5703 for [`typed`].
const HOME_TYPED: &str = concat!(
    "4040002c5703",                           // header, length 44
    "00090001486f6d6500",                     // 1 SSID "Home"
    "0013000274797065642070617373776f726400", // 2 passphrase "typed password"
    "0005000302",                             // 3 security: WPA/WPA2 Personal
    "0005000406",                             // 4 channel 6
);

/// The user types the password on the receiver while the iPhone shows its prompt: the
/// network the app sets ends the wait and answers what waits for it, and neither the end of
/// the wait nor the device's late answer replaces it.
#[test]
fn a_network_the_app_sets_during_the_wait_is_handed_over_and_kept() {
    let mut h = Harness::new(asking_config());
    assert_eq!(h.identify_and_authenticate().len(), 1, "0x5700");
    let request = empty(msg::REQUEST_ACCESSORY_WIFI_CONFIGURATION_INFORMATION);
    assert_eq!(h.exchange(&request), none());
    assert_eq!(h.exchange(&availability().to_message().unwrap()), none());
    h.events();
    h.accessory.set_wifi_credentials(typed()).unwrap();
    let answers = h.received();
    assert_eq!(
        answers.len(),
        2,
        "0x5703, then the waiting 0x4301: {answers:?}"
    );
    assert_eq!(encoded(&answers[0]), hex::decode(HOME_TYPED).unwrap());
    let start = CarPlayStartSession::from_message(&answers[1]).unwrap();
    assert_eq!(start.wireless.unwrap().passphrase, "typed password");
    assert_eq!(
        h.events(),
        [
            AccessoryEvent::WifiCredentialsSent,
            AccessoryEvent::StartSessionSent
        ]
    );
    assert_eq!(
        h.accessory.poll_timeout(),
        h.accessory.link.poll_timeout(),
        "no longer waiting"
    );
    // Where the wait would have ended: nothing changes.
    h.now += DEVICE_WIFI_WAIT;
    h.accessory.handle_timeout(h.now);
    assert_eq!(h.received(), none());
    assert_eq!(h.events(), []);
    // The user allows sharing on the iPhone after all: the answer is reported, and the
    // typed network stays.
    assert_eq!(h.exchange(&device_answer("Home", "phone password")), none());
    assert_eq!(
        h.events(),
        [AccessoryEvent::DeviceWifi(DeviceWifiOutcome::Answered {
            ssid: "Home".into(),
            problem: None
        })]
    );
    assert_eq!(h.accessory.config().wifi, Some(typed()));
    let ids = DeviceTransportIdentifiers {
        bluetooth: Some("AA:BB:CC:DD:EE:01".into()),
        usb: None,
    };
    let resent = only(h.exchange(&ids.to_message()));
    assert_eq!(encoded(&resent), hex::decode(HOME_TYPED).unwrap());
}

/// A network the app sets before the accessory asks is final as well: the device is not
/// asked (iOS would show its user the prompt for nothing), also after a link reset.
#[test]
fn a_network_the_app_sets_before_asking_is_handed_over_without_asking() {
    let mut h = Harness::new(asking_config());
    h.exchange(&empty(msg::START_IDENTIFICATION));
    h.accessory.set_wifi_credentials(typed()).unwrap();
    assert_eq!(h.exchange(&empty(msg::IDENTIFICATION_ACCEPTED)), none());
    assert_eq!(
        h.exchange(&empty(msg::AUTHENTICATION_SUCCEEDED)),
        none(),
        "no 0x5700"
    );
    let request = empty(msg::REQUEST_ACCESSORY_WIFI_CONFIGURATION_INFORMATION);
    let wifi = only(h.exchange(&request));
    assert_eq!(encoded(&wifi), hex::decode(HOME_TYPED).unwrap());
    let rst = Packet {
        control: Control::RST,
        seq: 0,
        ack: 0,
        session_id: 0,
        payload: Bytes::new(),
    };
    h.accessory.handle_input(&rst.encode().unwrap(), h.now);
    h.pump();
    h.events();
    assert_eq!(h.identify_and_authenticate(), none(), "no 0x5700");
    let wifi = only(h.exchange(&request));
    assert_eq!(encoded(&wifi), hex::decode(HOME_TYPED).unwrap());
    assert!(
        !h.events()
            .iter()
            .any(|event| matches!(event, AccessoryEvent::SharedNetwork(_))),
        "the app's network is not replaced"
    );
}

/// The wait ran out and the host's network went out without a password, also once more
/// after 0x4E0E; the user then types the password on the receiver. The phone, still on
/// Bluetooth, gets 0x5703 again at once with it, as with a late answer from the device; the
/// same network set again sends nothing.
#[test]
fn a_network_the_app_sets_after_0x5703_goes_out_again() {
    let mut h = Harness::new(asking_config());
    h.identify_and_authenticate();
    let request = empty(msg::REQUEST_ACCESSORY_WIFI_CONFIGURATION_INFORMATION);
    assert_eq!(h.exchange(&request), none());
    h.now += DEVICE_WIFI_WAIT;
    h.accessory.handle_timeout(h.now);
    let wifi = only(h.received());
    assert_eq!(
        encoded(&wifi),
        hex::decode(HOME_WITHOUT_PASSPHRASE).unwrap()
    );
    let ids = DeviceTransportIdentifiers {
        bluetooth: Some("AA:BB:CC:DD:EE:01".into()),
        usb: None,
    };
    let resent = only(h.exchange(&ids.to_message()));
    assert_eq!(
        encoded(&resent),
        hex::decode(HOME_WITHOUT_PASSPHRASE).unwrap()
    );
    h.events();
    h.accessory.set_wifi_credentials(typed()).unwrap();
    let again = only(h.received());
    assert_eq!(encoded(&again), hex::decode(HOME_TYPED).unwrap());
    assert_eq!(h.events(), [AccessoryEvent::WifiCredentialsSent]);
    h.accessory.set_wifi_credentials(typed()).unwrap();
    assert_eq!(h.received(), none(), "the same network again");
    // After the timeout, a late answer no longer counts once the app set the network.
    assert_eq!(h.exchange(&device_answer("Home", "phone password")), none());
    assert_eq!(h.accessory.config().wifi, Some(typed()));
    // 0x4301 hands over the typed network from now on.
    let start = only(h.exchange(&availability().to_message().unwrap()));
    let start = CarPlayStartSession::from_message(&start).unwrap();
    assert_eq!(start.wireless.unwrap().passphrase, "typed password");
}

/// Before the phone has asked for the network, a network the app sets is not sent
/// unasked.
#[test]
fn a_network_the_app_sets_before_0x5702_waits_for_it() {
    let mut h = Harness::new(asking_config());
    h.identify_and_authenticate();
    h.now += DEVICE_WIFI_WAIT;
    h.accessory.handle_timeout(h.now);
    assert_eq!(h.received(), none());
    h.accessory.set_wifi_credentials(typed()).unwrap();
    assert_eq!(h.received(), none());
    let request = empty(msg::REQUEST_ACCESSORY_WIFI_CONFIGURATION_INFORMATION);
    let wifi = only(h.exchange(&request));
    assert_eq!(encoded(&wifi), hex::decode(HOME_TYPED).unwrap());
}

/// A device that asks for the network (0x5702) or the endpoint (0x4300) before
/// authentication has succeeded is asked for its own network then; the answer waits.
#[test]
fn a_request_before_authentication_asks_the_device_first() {
    for request in [
        empty(msg::REQUEST_ACCESSORY_WIFI_CONFIGURATION_INFORMATION),
        availability().to_message().unwrap(),
    ] {
        let mut h = Harness::new(asking_config());
        h.exchange(&empty(msg::START_IDENTIFICATION));
        assert_eq!(h.exchange(&empty(msg::IDENTIFICATION_ACCEPTED)), none());
        let asked = only(h.exchange(&request));
        assert_eq!(encoded(&asked), hex::decode("404000065700").unwrap());
        assert!(h.events().contains(&AccessoryEvent::DeviceWifiRequested));
        assert_eq!(
            h.exchange(&empty(msg::AUTHENTICATION_SUCCEEDED)),
            none(),
            "asked once"
        );
    }
}

#[test]
fn without_asking_0x5701_is_not_handled() {
    let mut config = config();
    config.wifi = Some(wifi());
    let mut h = Harness::new(config);
    h.identify_and_authenticate();
    assert_eq!(h.exchange(&device_answer("Home", "phone password")), none());
    assert!(matches!(
        h.events().as_slice(),
        [AccessoryEvent::Unhandled(message)] if message.id == msg::WIFI_INFORMATION
    ));
}
