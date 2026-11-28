use super::*;

fn params() -> SyncParams {
    SyncParams {
        version: 1,
        max_outstanding_packets: 4,
        max_packet_len: 1024,
        retransmit_timeout_ms: 500,
        cumulative_ack_timeout_ms: 25,
        max_retransmissions: 5,
        max_cumulative_acks: 2,
        sessions: vec![SessionDescriptor {
            id: 10,
            kind: SessionType::Control,
            version: 1,
        }],
    }
}

fn accessory() -> Link {
    Link::new(LinkConfig {
        role: Role::Accessory,
        params: params(),
        initial_seq: 0xF0, // exercises wrap-around
        detect: DetectMode::Exchange,
    })
}

fn device() -> Link {
    let mut limits = params();
    limits.max_outstanding_packets = 2;
    Link::new(LinkConfig {
        role: Role::Device,
        params: limits,
        initial_seq: 0x7E,
        detect: DetectMode::Answer,
    })
}

/// Moves bytes between two links until both are quiet. `drop_filter` sees every chunk
/// travelling from `a` to `b` and returns true to drop it (simulating loss).
fn pump(
    a: &mut Link,
    b: &mut Link,
    now: Instant,
    mut drop_a_to_b: impl FnMut(&[u8]) -> bool,
) -> (Vec<LinkEvent>, Vec<LinkEvent>) {
    let mut events_a = Vec::new();
    let mut events_b = Vec::new();
    for _ in 0..1000 {
        let mut moved = false;
        while let Some(bytes) = a.poll_transmit(now) {
            moved = true;
            if !drop_a_to_b(&bytes) {
                b.handle_input(&bytes, now);
            }
        }
        while let Some(bytes) = b.poll_transmit(now) {
            moved = true;
            a.handle_input(&bytes, now);
        }
        events_a.extend(std::iter::from_fn(|| a.poll_event()));
        events_b.extend(std::iter::from_fn(|| b.poll_event()));
        if !moved {
            return (events_a, events_b);
        }
    }
    panic!("links never went quiet");
}

fn connect(now: Instant) -> (Link, Link) {
    let mut a = accessory();
    let mut d = device();
    a.start(now);
    d.start(now);
    let (ea, ed) = pump(&mut a, &mut d, now, |_| false);
    assert!(matches!(ea.as_slice(), [LinkEvent::Connected(_)]), "{ea:?}");
    assert!(matches!(ed.as_slice(), [LinkEvent::Connected(_)]), "{ed:?}");
    (a, d)
}

fn data_payloads(events: &[LinkEvent]) -> Vec<Bytes> {
    events
        .iter()
        .filter_map(|e| match e {
            LinkEvent::Data { payload, .. } => Some(payload.clone()),
            _ => None,
        })
        .collect()
}

#[test]
fn accessory_opens_with_detect_then_syn() {
    let now = Instant::now();
    let mut a = accessory();
    a.start(now);
    assert_eq!(a.poll_transmit(now).as_deref(), Some(&DETECT_SEQUENCE[..]));
    assert_eq!(a.poll_transmit(now), None);
    assert_eq!(a.state(), LinkState::Detecting);

    a.handle_input(&DETECT_SEQUENCE, now);
    let syn = a.poll_transmit(now).expect("SYN");
    let mut decoder = Decoder::new();
    decoder.extend(&syn);
    let Some(Frame::Packet(packet)) = decoder.next_frame() else {
        panic!("not a packet");
    };
    assert_eq!(packet.control, Control::SYN);
    assert_eq!(packet.seq, 0xF0);
    assert_eq!(packet.session_id, 0);
    assert_eq!(SyncParams::decode(&packet.payload), Ok(params()));
}

#[test]
fn handshake_negotiates_device_limits() {
    let (a, d) = connect(Instant::now());
    assert_eq!(a.state(), LinkState::Connected);
    assert_eq!(d.state(), LinkState::Connected);
    // The device clamped the window to 2; both ends agree.
    assert_eq!(a.params().map(|p| p.max_outstanding_packets), Some(2));
    assert_eq!(d.params().map(|p| p.max_outstanding_packets), Some(2));
}

#[test]
fn data_flows_both_ways_in_order_across_seq_wrap() {
    let now = Instant::now();
    let (mut a, mut d) = connect(now);
    for i in 0..40u8 {
        a.send(10, Bytes::from(vec![i; 3])).unwrap();
        d.send(10, Bytes::from(vec![!i; 2])).unwrap();
    }
    let (ea, ed) = pump(&mut a, &mut d, now, |_| false);
    let expected_at_device: Vec<Bytes> = (0..40u8).map(|i| Bytes::from(vec![i; 3])).collect();
    let expected_at_accessory: Vec<Bytes> = (0..40u8).map(|i| Bytes::from(vec![!i; 2])).collect();
    assert_eq!(data_payloads(&ed), expected_at_device);
    assert_eq!(data_payloads(&ea), expected_at_accessory);
    assert_eq!(a.poll_timeout(), None, "everything acknowledged");
}

#[test]
fn window_limits_packets_in_flight() {
    let now = Instant::now();
    let (mut a, _d) = connect(now);
    for i in 0..5u8 {
        a.send(10, Bytes::from(vec![i])).unwrap();
    }
    let mut sent = 0;
    while a.poll_transmit(now).is_some() {
        sent += 1;
    }
    assert_eq!(sent, 2, "negotiated window is 2");
}

#[test]
fn lost_packet_is_retransmitted_after_timeout() {
    let start = Instant::now();
    let (mut a, mut d) = connect(start);
    a.send(10, Bytes::from_static(b"one")).unwrap();
    a.send(10, Bytes::from_static(b"two")).unwrap();

    // Drop the first data packet on the wire.
    let mut dropped = false;
    let (_, ed) = pump(&mut a, &mut d, start, |bytes| {
        if !dropped && bytes.len() > HEADER_LEN {
            dropped = true;
            return true;
        }
        false
    });
    assert!(data_payloads(&ed).is_empty(), "gap must not be delivered");

    let deadline = a.poll_timeout().expect("retransmission timer armed");
    assert_eq!(deadline, start + Duration::from_millis(500));
    a.handle_timeout(deadline);
    let (_, ed) = pump(&mut a, &mut d, deadline, |_| false);
    assert_eq!(
        data_payloads(&ed),
        vec![Bytes::from_static(b"one"), Bytes::from_static(b"two")]
    );
    assert_eq!(a.poll_timeout(), None);
}

#[test]
fn duplicate_packet_is_not_delivered_twice() {
    let now = Instant::now();
    let (mut a, mut d) = connect(now);
    a.send(10, Bytes::from_static(b"once")).unwrap();
    let bytes = a.poll_transmit(now).unwrap();
    d.handle_input(&bytes, now);
    d.handle_input(&bytes, now);
    let events: Vec<_> = std::iter::from_fn(|| d.poll_event()).collect();
    assert_eq!(data_payloads(&events), vec![Bytes::from_static(b"once")]);
}

#[test]
fn link_fails_after_max_retransmissions() {
    let mut now = Instant::now();
    let (mut a, _d) = connect(now);
    a.send(10, Bytes::from_static(b"lost")).unwrap();
    while a.poll_transmit(now).is_some() {}
    let mut failed = false;
    for _ in 0..20 {
        let Some(deadline) = a.poll_timeout() else {
            break;
        };
        now = deadline;
        a.handle_timeout(now);
        while a.poll_transmit(now).is_some() {}
        if let Some(LinkEvent::Failed(LinkFailure::RetransmissionsExhausted)) = a.poll_event() {
            failed = true;
            break;
        }
    }
    assert!(failed);
    assert_eq!(a.state(), LinkState::Failed);
    assert_eq!(a.send(10, Bytes::new()), Err(SendError::Failed));
}

#[test]
fn syn_is_retried_until_answered() {
    let start = Instant::now();
    let mut a = accessory();
    a.start(start);
    while a.poll_transmit(start).is_some() {}
    a.handle_input(&DETECT_SEQUENCE, start);
    while a.poll_transmit(start).is_some() {} // SYN lost
    let deadline = a.poll_timeout().expect("SYN retry armed");
    a.handle_timeout(deadline);
    let retry = a.poll_transmit(deadline).expect("SYN resent");
    let mut d = device();
    d.handle_input(&retry, deadline);
    let (ea, _) = pump(&mut a, &mut d, deadline, |_| false);
    assert!(matches!(ea.as_slice(), [LinkEvent::Connected(_)]));
}

#[test]
fn rejects_reserved_session_and_oversized_payload() {
    let (mut a, _) = connect(Instant::now());
    assert_eq!(a.send(0, Bytes::new()), Err(SendError::ReservedSession));
    let max = a.max_payload_len();
    assert_eq!(max, 1024 - HEADER_LEN - 1);
    assert_eq!(
        a.send(10, Bytes::from(vec![0; max + 1])),
        Err(SendError::TooLarge { len: max + 1, max })
    );
}

#[test]
fn peer_reset_triggers_resync() {
    let now = Instant::now();
    let (mut a, mut d) = connect(now);
    let rst = Packet {
        control: Control::RST,
        seq: 0,
        ack: 0,
        session_id: 0,
        payload: Bytes::new(),
    }
    .encode()
    .unwrap();
    a.handle_input(&rst, now);
    assert_eq!(a.poll_event(), Some(LinkEvent::PeerReset));
    let (ea, _) = pump(&mut a, &mut d, now, |_| false);
    assert!(
        ea.iter().any(|e| matches!(e, LinkEvent::Connected(_))),
        "{ea:?}"
    );
    assert_eq!(a.state(), LinkState::Connected);
}

/// A peer that answers every SYN with RST: each RST brings the next SYN at once, and they
/// count against the SYN budget, so the link fails once it is spent. Before, each RST gave
/// the budget back, and the SYN and RST went back and forth for as long as the peer kept
/// it up, with no timer involved.
#[test]
fn a_peer_that_resets_every_syn_spends_the_syn_budget() {
    let now = Instant::now();
    let mut a = accessory();
    a.start(now);
    drain(&mut a, now);
    a.handle_input(&DETECT_SEQUENCE, now);
    let rst = Packet {
        control: Control::RST,
        seq: 0,
        ack: 0,
        session_id: 0,
        payload: Bytes::new(),
    }
    .encode()
    .unwrap();
    let mut syns = 0;
    for _ in 0..1000 {
        let sent = drain(&mut a, now);
        if sent.is_empty() {
            break;
        }
        for bytes in sent {
            assert_eq!(one_packet(&bytes).control, Control::SYN);
            syns += 1;
            a.handle_input(&rst, now);
        }
    }
    assert_eq!(syns, MAX_SYN_ATTEMPTS);
    assert_eq!(a.state(), LinkState::Failed);
    let events: Vec<LinkEvent> = std::iter::from_fn(|| a.poll_event()).collect();
    assert_eq!(
        events.last(),
        Some(&LinkEvent::Failed(LinkFailure::SyncTimeout))
    );
    assert_eq!(a.poll_timeout(), None);
}

/// A reset of a working link starts a fresh handshake, with the whole SYN budget.
#[test]
fn a_reset_of_a_working_link_gets_a_fresh_syn_budget() {
    let start = Instant::now();
    let (mut a, _d) = connect(start);
    let rst = Packet {
        control: Control::RST,
        seq: 0,
        ack: 0,
        session_id: 0,
        payload: Bytes::new(),
    }
    .encode()
    .unwrap();
    a.handle_input(&rst, start);
    let mut now = start;
    let mut syns = 0;
    loop {
        for bytes in drain(&mut a, now) {
            assert_eq!(one_packet(&bytes).control, Control::SYN);
            syns += 1;
        }
        let Some(deadline) = a.poll_timeout() else {
            break;
        };
        now = deadline;
        a.handle_timeout(now);
    }
    assert_eq!(syns, MAX_SYN_ATTEMPTS);
    assert_eq!(a.state(), LinkState::Failed);
}

/// Decodes every frame in `bytes`.
fn frames(bytes: &[u8]) -> Vec<Frame> {
    let mut decoder = Decoder::new();
    decoder.extend(bytes);
    std::iter::from_fn(|| decoder.next_frame()).collect()
}

/// Decodes `bytes` as exactly one packet.
fn one_packet(bytes: &[u8]) -> Packet {
    match frames(bytes).as_slice() {
        [Frame::Packet(packet)] => packet.clone(),
        other => panic!("expected one packet, got {other:?}"),
    }
}

fn drain(link: &mut Link, now: Instant) -> Vec<Bytes> {
    std::iter::from_fn(|| link.poll_transmit(now)).collect()
}

fn syn_from_peer(control: Control, seq: u8, ack: u8, params: &SyncParams) -> Bytes {
    Packet {
        control,
        seq,
        ack,
        session_id: 0,
        payload: params.encode(),
    }
    .encode()
    .unwrap()
}

#[test]
fn detect_repeats_every_second_then_fails() {
    let start = Instant::now();
    let mut a = accessory();
    a.start(start);
    let mut now = start;
    let mut markers = 0;
    loop {
        for bytes in drain(&mut a, now) {
            assert_eq!(bytes.as_ref(), DETECT_SEQUENCE, "only detect sequences");
            markers += 1;
        }
        let Some(deadline) = a.poll_timeout() else {
            break;
        };
        assert_eq!(deadline, now + DETECT_RETRY_INTERVAL);
        now = deadline;
        a.handle_timeout(now);
    }
    assert_eq!(markers, MAX_DETECT_ATTEMPTS);
    assert_eq!(now, start + DETECT_RETRY_INTERVAL * MAX_DETECT_ATTEMPTS);
    assert_eq!(a.state(), LinkState::Failed);
    assert_eq!(
        a.poll_event(),
        Some(LinkEvent::Failed(LinkFailure::DetectTimeout))
    );
}

#[test]
fn syn_waits_for_the_peer_detect_sequence() {
    let start = Instant::now();
    let mut a = accessory();
    a.start(start);
    assert_eq!(
        drain(&mut a, start),
        vec![Bytes::from_static(&DETECT_SEQUENCE)]
    );
    // A second passes without the peer: another detect sequence, still no SYN.
    let later = start + DETECT_RETRY_INTERVAL;
    a.handle_timeout(later);
    assert_eq!(
        drain(&mut a, later),
        vec![Bytes::from_static(&DETECT_SEQUENCE)]
    );
    assert_eq!(a.state(), LinkState::Detecting);
    // The peer's detect sequence triggers SYN, retried every 500 ms.
    a.handle_input(&DETECT_SEQUENCE, later);
    let sent = drain(&mut a, later);
    assert_eq!(sent.len(), 1);
    assert_eq!(one_packet(&sent[0]).control, Control::SYN);
    assert_eq!(a.state(), LinkState::Syncing);
    assert_eq!(a.poll_timeout(), Some(later + SYN_RETRY_INTERVAL));
    // Further detect sequences (answers to our earlier ones) change nothing.
    a.handle_input(&DETECT_SEQUENCE, later);
    assert_eq!(drain(&mut a, later), Vec::<Bytes>::new());
}

#[test]
fn syn_retries_every_half_second_then_fails() {
    let start = Instant::now();
    let mut a = accessory();
    a.start(start);
    drain(&mut a, start);
    a.handle_input(&DETECT_SEQUENCE, start);
    let mut now = start;
    let mut syns = 0;
    loop {
        for bytes in drain(&mut a, now) {
            let packet = one_packet(&bytes);
            assert_eq!(packet.control, Control::SYN);
            assert_eq!(packet.seq, 0xF0, "every retry reuses the SYN PSN");
            syns += 1;
        }
        let Some(deadline) = a.poll_timeout() else {
            break;
        };
        assert_eq!(deadline, now + SYN_RETRY_INTERVAL);
        now = deadline;
        a.handle_timeout(now);
    }
    assert_eq!(syns, MAX_SYN_ATTEMPTS);
    assert_eq!(
        a.poll_event(),
        Some(LinkEvent::Failed(LinkFailure::SyncTimeout))
    );
}

#[test]
fn peer_syn_before_detect_is_accepted() {
    let now = Instant::now();
    let mut a = accessory();
    a.start(now);
    drain(&mut a, now);
    let peer = SyncParams {
        max_outstanding_packets: 9,
        max_packet_len: 300,
        ..params()
    };
    // The peer skips the detect sequence and proposes parameters itself.
    a.handle_input(&syn_from_peer(Control::SYN, 0x33, 0, &peer), now);
    let sent: Vec<Packet> = drain(&mut a, now).iter().map(|b| one_packet(b)).collect();
    assert_eq!(sent.len(), 2, "{sent:?}");
    assert_eq!(sent[0].control, Control::SYN, "our own SYN goes out");
    assert_eq!(
        sent[1].control,
        Control::ACK,
        "the peer's SYN is acknowledged"
    );
    assert_eq!(sent[1].ack, 0x33);
    assert_eq!(a.state(), LinkState::Syncing);
    // The link comes up when the peer acknowledges our SYN.
    let ack = Packet {
        control: Control::ACK,
        seq: 0x33,
        ack: 0xF0,
        session_id: 0,
        payload: Bytes::new(),
    };
    a.handle_input(&ack.encode().unwrap(), now);
    assert_eq!(a.poll_event(), Some(LinkEvent::Connected(peer.clone())));
    assert_eq!(a.peer_params(), Some(&peer));
    assert_eq!(a.max_payload_len(), 300 - HEADER_LEN - 1);
}

#[test]
fn adopts_peer_parameters_for_transmission() {
    let now = Instant::now();
    let mut a = accessory();
    a.start(now);
    drain(&mut a, now);
    a.handle_input(&DETECT_SEQUENCE, now);
    drain(&mut a, now);
    // The peer announces a window of 3, 200-byte packets and its own timers.
    let peer = SyncParams {
        max_outstanding_packets: 3,
        max_packet_len: 200,
        retransmit_timeout_ms: 777,
        max_retransmissions: 1,
        ..params()
    };
    a.handle_input(
        &syn_from_peer(Control::SYN | Control::ACK, 0x10, 0xF0, &peer),
        now,
    );
    assert_eq!(a.poll_event(), Some(LinkEvent::Connected(peer.clone())));
    let ack = one_packet(&drain(&mut a, now)[0]);
    assert_eq!((ack.control, ack.seq, ack.ack), (Control::ACK, 0xF0, 0x10));

    assert_eq!(a.max_payload_len(), 190);
    assert!(matches!(
        a.send(10, Bytes::from(vec![0; 191])),
        Err(SendError::TooLarge { len: 191, max: 190 })
    ));
    for i in 0..5u8 {
        a.send(10, Bytes::from(vec![i])).unwrap();
    }
    let sent = drain(&mut a, now);
    assert_eq!(sent.len(), 3, "the peer's window of 3 applies");
    assert_eq!(
        one_packet(&sent[0]).seq,
        0xF1,
        "first data PSN is SYN PSN + 1"
    );
    assert_eq!(
        a.poll_timeout(),
        Some(now + Duration::from_millis(777)),
        "the peer's retransmission timeout applies"
    );
}

#[test]
fn device_announces_its_own_limits_and_echoes_timers() {
    let now = Instant::now();
    let mut a = accessory();
    let mut d = Link::new(LinkConfig::device(
        SyncParams {
            max_outstanding_packets: 127,
            max_packet_len: u16::MAX,
            ..params()
        },
        0x1D,
    ));
    a.start(now);
    pump(&mut a, &mut d, now, |_| false);
    let answer = a.params().expect("connected").clone();
    assert_eq!(answer.max_outstanding_packets, 127);
    assert_eq!(answer.max_packet_len, u16::MAX);
    assert_eq!(answer.retransmit_timeout_ms, params().retransmit_timeout_ms);
    assert_eq!(answer.sessions, params().sessions);
    // The device transmits within the accessory's limits.
    assert_eq!(d.peer_params(), Some(&params()));
    assert_eq!(d.max_payload_len(), 1024 - HEADER_LEN - 1);
    for i in 0..10u8 {
        d.send(10, Bytes::from(vec![i])).unwrap();
    }
    assert_eq!(drain(&mut d, now).len(), 4, "accessory window of 4");
}

#[test]
fn lost_handshake_ack_is_recovered_by_syn_ack_retransmission() {
    let start = Instant::now();
    let mut a = accessory();
    let mut d = device();
    a.start(start);
    // Drop the accessory's ACK of the SYN+ACK.
    let (ea, ed) = pump(&mut a, &mut d, start, |bytes| {
        bytes.len() == HEADER_LEN && one_packet(bytes).control == Control::ACK
    });
    assert!(matches!(ea.as_slice(), [LinkEvent::Connected(_)]));
    assert!(ed.is_empty(), "device still waits for the ACK");
    assert_eq!(d.state(), LinkState::Syncing);
    let deadline = d.poll_timeout().expect("SYN+ACK retry armed");
    assert_eq!(deadline, start + SYN_RETRY_INTERVAL);
    d.handle_timeout(deadline);
    let (ea, ed) = pump(&mut a, &mut d, deadline, |_| false);
    assert!(
        ea.is_empty(),
        "no second Connected on the accessory: {ea:?}"
    );
    assert!(matches!(ed.as_slice(), [LinkEvent::Connected(_)]));
}

#[test]
fn detect_sequence_after_connect_is_ignored() {
    let now = Instant::now();
    let (mut a, _d) = connect(now);
    a.handle_input(&DETECT_SEQUENCE, now);
    assert_eq!(a.state(), LinkState::Connected);
    assert_eq!(a.poll_event(), None);
    assert_eq!(drain(&mut a, now), Vec::<Bytes>::new());
}

#[test]
fn zero_ack_profile_sends_syn_without_waiting_and_never_pure_acks() {
    let now = Instant::now();
    let mut a = Link::new(LinkConfig::zero_ack_accessory(0x05));
    let mut d = Link::new(LinkConfig::device(
        SyncParams {
            max_outstanding_packets: 127,
            max_packet_len: u16::MAX,
            ..params()
        },
        0x40,
    ));
    a.start(now);
    // Detect sequence and SYN back to back, without the peer's detect sequence.
    let opening = drain(&mut a, now);
    assert_eq!(opening.len(), 2);
    assert_eq!(opening[0].as_ref(), DETECT_SEQUENCE);
    let syn = one_packet(&opening[1]);
    assert_eq!(syn.control, Control::SYN);
    assert_eq!(SyncParams::decode(&syn.payload), Ok(SyncParams::zero_ack()));
    for chunk in &opening {
        d.handle_input(chunk, now);
    }
    let (ea, ed) = pump(&mut a, &mut d, now, |_| false);
    assert!(matches!(ea.as_slice(), [LinkEvent::Connected(_)]), "{ea:?}");
    assert!(matches!(ed.as_slice(), [LinkEvent::Connected(_)]), "{ed:?}");
    assert!(a.is_zero_ack() && d.is_zero_ack());

    // Far more packets than any window, both ways; nothing kept in flight, no pure ACKs.
    for i in 0..50u8 {
        a.send(10, Bytes::from(vec![i; 2])).unwrap();
        d.send(10, Bytes::from(vec![!i; 3])).unwrap();
    }
    let a_out = drain(&mut a, now);
    let d_out = drain(&mut d, now);
    assert_eq!(a_out.len(), 50);
    assert_eq!(d_out.len(), 50);
    for chunk in &d_out {
        a.handle_input(chunk, now);
    }
    for chunk in &a_out {
        d.handle_input(chunk, now);
    }
    assert!(
        drain(&mut a, now).is_empty(),
        "no pure ACKs from the accessory"
    );
    assert!(
        drain(&mut d, now).is_empty(),
        "no pure ACKs from the device"
    );
    assert_eq!(a.poll_timeout(), None, "no retransmission timer");
    assert_eq!(d.poll_timeout(), None);
    let at_device: Vec<_> = std::iter::from_fn(|| d.poll_event()).collect();
    let at_accessory: Vec<_> = std::iter::from_fn(|| a.poll_event()).collect();
    assert_eq!(data_payloads(&at_device).len(), 50);
    assert_eq!(data_payloads(&at_accessory).len(), 50);
    // A replayed packet is dropped; a skipped PSN does not stall the link.
    a.handle_input(&d_out[49], now);
    assert_eq!(a.poll_event(), None);
    let skipped = Packet {
        control: Control::ACK,
        seq: one_packet(&d_out[49]).seq.wrapping_add(2),
        ack: 0,
        session_id: 10,
        payload: Bytes::from_static(b"after gap"),
    };
    a.handle_input(&skipped.encode().unwrap(), now);
    assert_eq!(
        data_payloads(&[a.poll_event().expect("delivered")]),
        vec![Bytes::from_static(b"after gap")]
    );
}

#[test]
fn retransmission_budget_counts_rounds_without_progress() {
    let start = Instant::now();
    let mut a = Link::new(LinkConfig {
        params: SyncParams {
            max_retransmissions: 2,
            ..params()
        },
        ..LinkConfig::bluetooth_accessory(0x10)
    });
    let mut d = device();
    a.start(start);
    pump(&mut a, &mut d, start, |_| false);
    let mut now = start;
    a.send(10, Bytes::from_static(b"A")).unwrap();
    a.send(10, Bytes::from_static(b"B")).unwrap();
    assert_eq!(drain(&mut a, now).len(), 2, "first transmission: both lost");
    // Each round resends the window [A, B]. Round 1 loses A; round 2 (A's last allowed
    // retransmission) loses B.
    for (round, deliver) in [(1, 1), (2, 0)] {
        now = a.poll_timeout().expect("retransmission timer");
        a.handle_timeout(now);
        let window = drain(&mut a, now);
        assert_eq!(window.len(), 2, "round {round} resends the window");
        d.handle_input(&window[deliver], now);
        for ack in drain(&mut d, now) {
            a.handle_input(&ack, now);
        }
    }
    // A got through. B was already sent three times, but only because of A: it still
    // has its full budget and is delivered on the next round.
    now = a.poll_timeout().expect("B still outstanding");
    a.handle_timeout(now);
    assert_eq!(a.state(), LinkState::Connected);
    let (_, ed) = pump(&mut a, &mut d, now, |_| false);
    let at_device: Vec<_> = std::iter::from_fn(|| d.poll_event()).chain(ed).collect();
    assert_eq!(
        data_payloads(&at_device),
        vec![Bytes::from_static(b"A"), Bytes::from_static(b"B")]
    );
    assert_eq!(a.poll_timeout(), None);
}

#[test]
fn eak_with_nothing_in_flight_keeps_the_pending_ack() {
    let now = Instant::now();
    let (mut a, mut d) = connect(now);
    d.send(10, Bytes::from_static(b"data")).unwrap();
    let data = d.poll_transmit(now).expect("data packet");
    let data_seq = one_packet(&data).seq;
    // An EAK right behind the data, while the accessory has nothing outstanding.
    let eak = Packet {
        control: Control::ACK | Control::EAK,
        seq: data_seq,
        ack: 0xF0,
        session_id: 0,
        payload: Bytes::from_static(&[0xF1]),
    }
    .encode()
    .unwrap();
    a.handle_input(&[data.as_ref(), eak.as_ref()].concat(), now);
    let sent: Vec<Packet> = drain(&mut a, now).iter().map(|b| one_packet(b)).collect();
    assert_eq!(sent.len(), 1, "the data is still acknowledged: {sent:?}");
    assert_eq!((sent[0].control, sent[0].ack), (Control::ACK, data_seq));
}

/// A failed link sends nothing more, also not what it queued earlier in the same input:
/// here the retransmission one EAK asked for, just before the next EAK found the budget
/// spent. The drivers write what the link queued before they see its events, so that
/// retransmission went out after the failure.
#[test]
fn a_failed_link_transmits_nothing_more() {
    let mut now = Instant::now();
    let (mut a, _d) = connect(now);
    a.send(10, Bytes::from_static(b"lost")).unwrap();
    assert_eq!(drain(&mut a, now).len(), 1);
    // Four of the five retransmissions on the timer.
    for _ in 0..4 {
        now = a.poll_timeout().expect("retransmission timer");
        a.handle_timeout(now);
        assert_eq!(drain(&mut a, now).len(), 1);
    }
    // EAK for the lost packet (0xF1), acknowledging only the SYN (0xF0).
    let eak = Packet {
        control: Control::ACK | Control::EAK,
        seq: 0x7E,
        ack: 0xF0,
        session_id: 0,
        payload: Bytes::from_static(&[0xF1]),
    }
    .encode()
    .unwrap();
    // The first EAK takes the fifth retransmission, the second finds none left.
    a.handle_input(&[eak.as_ref(), eak.as_ref()].concat(), now);
    assert_eq!(
        a.poll_event(),
        Some(LinkEvent::Failed(LinkFailure::RetransmissionsExhausted))
    );
    assert_eq!(a.state(), LinkState::Failed);
    assert_eq!(a.poll_transmit(now), None);
    assert_eq!(a.poll_timeout(), None);
}

#[test]
fn peer_packet_limit_without_room_for_a_payload_is_refused() {
    let now = Instant::now();
    let answer = |max_packet_len| {
        let mut a = accessory();
        a.start(now);
        drain(&mut a, now);
        a.handle_input(&DETECT_SEQUENCE, now);
        drain(&mut a, now);
        let peer = SyncParams {
            max_packet_len,
            ..params()
        };
        a.handle_input(
            &syn_from_peer(Control::SYN | Control::ACK, 0x10, 0xF0, &peer),
            now,
        );
        a
    };
    // 10 bytes is a header and a checksum: no data packet fits, so nothing could be sent.
    let mut refused = answer(10);
    assert_eq!(refused.state(), LinkState::Syncing);
    assert_eq!(refused.poll_event(), None);
    assert_eq!(
        drain(&mut refused, now),
        Vec::<Bytes>::new(),
        "not acknowledged"
    );
    // The SYN is retried and the link fails as for no answer at all.
    let mut a = accessory();
    a.start(now);
    drain(&mut a, now);
    a.handle_input(&DETECT_SEQUENCE, now);
    while let Some(at) = a.poll_timeout() {
        let peer = SyncParams {
            max_packet_len: 0,
            ..params()
        };
        a.handle_input(
            &syn_from_peer(Control::SYN | Control::ACK, 0x10, 0xF0, &peer),
            at,
        );
        a.handle_timeout(at);
        drain(&mut a, at);
    }
    assert_eq!(
        std::iter::from_fn(|| a.poll_event()).last(),
        Some(LinkEvent::Failed(LinkFailure::SyncTimeout))
    );
    // 11 bytes carries one payload byte: accepted.
    let mut smallest = answer(11);
    assert_eq!(smallest.state(), LinkState::Connected);
    assert_eq!(smallest.max_payload_len(), 1);
    assert!(matches!(
        smallest.poll_event(),
        Some(LinkEvent::Connected(_))
    ));
}

#[test]
fn a_peer_that_resyncs_with_new_parameters_is_held_to_them() {
    let now = Instant::now();
    let (mut a, _d) = connect(now);
    // In flight on the old link; the resync drops it.
    a.send(10, Bytes::from_static(b"old")).unwrap();
    drain(&mut a, now);
    let smaller = SyncParams {
        max_outstanding_packets: 1,
        max_packet_len: 100,
        retransmit_timeout_ms: 300,
        ..params()
    };
    a.handle_input(&syn_from_peer(Control::SYN, 0x33, 0, &smaller), now);
    assert_eq!(a.poll_event(), Some(LinkEvent::PeerReset));
    let sent = drain(&mut a, now);
    assert_eq!(sent.len(), 2, "{sent:?}");
    let syn = one_packet(&sent[0]);
    assert_eq!((syn.control, syn.seq, syn.ack), (Control::SYN, 0xF0, 0));
    assert_eq!(SyncParams::decode(&syn.payload), Ok(params()));
    // ACK, PSN 0xF0, acknowledging the peer's SYN (0x33).
    assert_eq!(sent[1].as_ref(), hex::decode("ff5a000940f033003b").unwrap());
    assert_eq!(a.poll_timeout(), Some(now + SYN_RETRY_INTERVAL));

    // The peer acknowledges our SYN: the link is up on the peer's new parameters.
    let ack = Packet {
        control: Control::ACK,
        seq: 0x33,
        ack: 0xF0,
        session_id: 0,
        payload: Bytes::new(),
    };
    a.handle_input(&ack.encode().unwrap(), now);
    assert_eq!(a.poll_event(), Some(LinkEvent::Connected(smaller)));
    assert_eq!(a.max_payload_len(), 90);
    for i in 0..3u8 {
        a.send(10, Bytes::from(vec![i])).unwrap();
    }
    let sent = drain(&mut a, now);
    assert_eq!(sent.len(), 1, "the new window of 1");
    let first = one_packet(&sent[0]);
    assert_eq!(
        (first.seq, first.ack, first.payload.as_ref()),
        (0xF1, 0x33, &[0][..])
    );
    assert_eq!(a.poll_timeout(), Some(now + Duration::from_millis(300)));
}

#[test]
fn retransmission_across_the_sequence_wrap() {
    let start = Instant::now();
    let (mut a, mut d) = connect(start);
    // PSNs 0xF1-0xFE go through; 0xFF and 0x00 are lost.
    for i in 0..14u8 {
        a.send(10, Bytes::from(vec![i])).unwrap();
    }
    let (_, ed) = pump(&mut a, &mut d, start, |_| false);
    assert_eq!(data_payloads(&ed).len(), 14);
    a.send(10, Bytes::from_static(b"FF")).unwrap();
    a.send(10, Bytes::from_static(b"00")).unwrap();
    let lost: Vec<Packet> = drain(&mut a, start).iter().map(|b| one_packet(b)).collect();
    assert_eq!(lost.iter().map(|p| p.seq).collect::<Vec<_>>(), [0xFF, 0x00]);

    let deadline = a.poll_timeout().expect("retransmission timer");
    a.handle_timeout(deadline);
    let resent: Vec<Packet> = drain(&mut a, deadline)
        .iter()
        .map(|b| one_packet(b))
        .collect();
    assert_eq!(resent, lost, "the same packets under the same PSNs");
    for packet in &resent {
        d.handle_input(&packet.encode().unwrap(), deadline);
    }
    let (_, ed) = pump(&mut a, &mut d, deadline, |_| false);
    assert_eq!(
        data_payloads(&ed),
        [Bytes::from_static(b"FF"), Bytes::from_static(b"00")]
    );
    assert_eq!(a.poll_timeout(), None, "the ACK of 0x00 covers 0xFF too");
}

#[test]
fn packets_and_acks_outside_the_window_change_nothing() {
    let now = Instant::now();
    let (mut a, _d) = connect(now);
    let data = |seq: u8| {
        Packet {
            control: Control::ACK,
            seq,
            ack: 0xF0,
            session_id: 10,
            payload: Bytes::from(vec![seq]),
        }
        .encode()
        .unwrap()
    };
    // ACK, PSN 0xF0, acknowledging 0x7F.
    let ack_7f = Bytes::from(hex::decode("ff5a000940f07f00ef").unwrap());
    // The device's SYN+ACK was 0x7E, so its first data packet is 0x7F.
    a.handle_input(&data(0x7F), now);
    assert_eq!(
        data_payloads(&[a.poll_event().expect("delivered")]),
        [Bytes::from_static(&[0x7F])]
    );
    assert_eq!(drain(&mut a, now), std::slice::from_ref(&ack_7f));
    // A duplicate, the SYN+ACK's PSN, PSNs behind, a gap, and half the space ahead.
    for seq in [0x7F, 0x7E, 0x00, 0x81, 0xFE, 0xFF] {
        a.handle_input(&data(seq), now);
        assert_eq!(a.poll_event(), None, "PSN {seq:#04x} not delivered");
        assert_eq!(
            drain(&mut a, now),
            std::slice::from_ref(&ack_7f),
            "PSN {seq:#04x}"
        );
    }
    a.handle_input(&data(0x80), now);
    assert_eq!(
        data_payloads(&[a.poll_event().expect("delivered")]),
        [Bytes::from_static(&[0x80])]
    );

    // An ACK of the SYN, or of a PSN half the space back, releases nothing in flight.
    a.send(10, Bytes::from_static(b"kept")).unwrap();
    drain(&mut a, now);
    for stale in [0xF0, 0x72] {
        let ack = Packet {
            control: Control::ACK,
            seq: 0x80,
            ack: stale,
            session_id: 0,
            payload: Bytes::new(),
        };
        a.handle_input(&ack.encode().unwrap(), now);
        assert_eq!(a.in_flight.len(), 1, "ACK {stale:#04x}");
    }
}

#[test]
fn corrupted_packets_are_dropped_and_recovered_by_retransmission() {
    let start = Instant::now();
    let (mut a, mut d) = connect(start);
    a.send(10, Bytes::from_static(b"one")).unwrap();
    a.send(10, Bytes::from_static(b"two")).unwrap();
    let sent = drain(&mut a, start);
    assert_eq!(sent.len(), 2);
    // "one" with a flipped payload bit (payload checksum fails), "two" with a flipped PSN
    // bit (header checksum fails).
    let mut one = sent[0].to_vec();
    one[HEADER_LEN] ^= 0x01;
    let mut two = sent[1].to_vec();
    two[5] ^= 0x01;
    d.handle_input(&one, start);
    d.handle_input(&two, start);
    assert_eq!(d.poll_event(), None);
    assert_eq!(d.decoder.corrupt_packets(), 1);
    assert_eq!(
        drain(&mut d, start),
        Vec::<Bytes>::new(),
        "nothing to acknowledge"
    );

    let deadline = a.poll_timeout().expect("retransmission timer");
    assert_eq!(deadline, start + Duration::from_millis(500));
    a.handle_timeout(deadline);
    let (_, ed) = pump(&mut a, &mut d, deadline, |_| false);
    assert_eq!(
        data_payloads(&ed),
        [Bytes::from_static(b"one"), Bytes::from_static(b"two")]
    );
    assert_eq!(a.poll_timeout(), None);
}
