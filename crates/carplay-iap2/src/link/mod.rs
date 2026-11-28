//! The iAP2 link layer: framing, link synchronization, acknowledgement and retransmission.
//!
//! [`Link`] is a sans-IO state machine. The caller feeds it received bytes and the current
//! time, drains bytes to transmit and events, and calls [`Link::handle_timeout`] when the
//! deadline from [`Link::poll_timeout`] passes. Both roles are implemented: the accessory
//! (which proposes link parameters) for the product, and the device (which answers) for the
//! simulator and tests.
//!
//! Handshake, accessory side (Bluetooth, [`DetectMode::Exchange`]):
//!
//! 1. send the detect sequence on start and every [`DETECT_RETRY_INTERVAL`], at most
//!    [`MAX_DETECT_ATTEMPTS`] times;
//! 2. once the peer's detect sequence (or a SYN) arrives, send SYN every
//!    [`SYN_RETRY_INTERVAL`], at most [`MAX_SYN_ATTEMPTS`] times;
//! 3. on the device's SYN+ACK acknowledging our SYN, adopt its parameters for transmission,
//!    send ACK, and the link is up.
//!
//! Each side transmits with the *peer's* parameters: the window is the peer's maximum
//! outstanding packets, the payload limit derives from the peer's maximum packet length,
//! and the timers are the peer's. A SYN with an unknown link version, or with a maximum
//! packet length that leaves no room for a payload, is ignored. When all four timers and
//! counters are zero
//! ([`SyncParams::is_zero_ack`]) the link runs without acknowledgements: no retransmission
//! timer, no pure ACKs, nothing kept in flight. That profile is used when iAP2 is tunnelled
//! inside AirPlay, where the accessory sends the detect sequence and SYN back to back
//! ([`DetectMode::Immediate`]).

mod packet;
mod sync;

use std::collections::VecDeque;
use std::time::{Duration, Instant};

use bytes::Bytes;
pub use packet::{
    Control, DETECT_SEQUENCE, Decoder, EncodeError, Frame, HEADER_LEN, MAX_PAYLOAD_LEN, Packet,
    checksum,
};
pub use sync::{
    CONTROL_SESSION_ID, FILE_TRANSFER_SESSION_ID, FILE_TRANSFER_SESSION_VERSION, LINK_VERSION,
    SessionDescriptor, SessionType, SyncParams, SyncParseError,
};
use tracing::{debug, trace, warn};

/// Interval between detect sequences while the accessory waits for the peer's.
pub const DETECT_RETRY_INTERVAL: Duration = Duration::from_secs(1);
/// Detect sequences the accessory sends before giving up.
pub const MAX_DETECT_ATTEMPTS: u32 = 30;
/// Interval between SYN (accessory) or SYN+ACK (device) retransmissions.
pub const SYN_RETRY_INTERVAL: Duration = Duration::from_millis(500);
/// SYN (or SYN+ACK) transmissions before giving up.
pub const MAX_SYN_ATTEMPTS: u32 = 20;
/// Largest window adopted from a peer's parameters.
const MAX_WINDOW: u8 = 127;
/// Smallest maximum packet length accepted from a peer: a header, one payload byte and its
/// checksum.
const MIN_PEER_PACKET_LEN: usize = HEADER_LEN + 2;

/// Which end of the link this is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Role {
    /// The accessory: sends the detect sequence and proposes link parameters.
    Accessory,
    /// The Apple device: answers the detect sequence and confirms link parameters.
    Device,
}

/// How the accessory uses the detect sequence before link synchronization.
///
/// A device always answers each detect sequence it receives with its own.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DetectMode {
    /// Bluetooth: send the detect sequence on start and every second (up to 30 times), and
    /// send SYN only once the peer's detect sequence (or a SYN) has arrived.
    Exchange,
    /// Tunnel (zero-ACK profile): send the detect sequence and SYN at once, without waiting
    /// for the peer's detect sequence.
    Immediate,
    /// Stay silent until the peer's detect sequence arrives, answer it, then send SYN.
    Answer,
}

/// Link configuration.
#[derive(Debug, Clone)]
pub struct LinkConfig {
    /// This end's role.
    pub role: Role,
    /// Accessory: the parameters to propose in SYN. Device: the receive limits (maximum
    /// outstanding packets and packet length) to announce in SYN+ACK; the timers and the
    /// session list of the accessory's proposal are echoed back.
    pub params: SyncParams,
    /// Sequence number of the first SYN (or SYN+ACK) this end sends.
    pub initial_seq: u8,
    /// Accessory only: how the detect sequence is exchanged.
    pub detect: DetectMode,
}

impl LinkConfig {
    /// Accessory over Bluetooth: [`SyncParams::bluetooth_default`], detect exchange.
    pub fn bluetooth_accessory(initial_seq: u8) -> Self {
        Self {
            role: Role::Accessory,
            params: SyncParams::bluetooth_default(),
            initial_seq,
            detect: DetectMode::Exchange,
        }
    }

    /// Accessory inside the AirPlay tunnel: [`SyncParams::zero_ack`], detect sequence and
    /// SYN sent back to back.
    pub fn zero_ack_accessory(initial_seq: u8) -> Self {
        Self {
            role: Role::Accessory,
            params: SyncParams::zero_ack(),
            initial_seq,
            detect: DetectMode::Immediate,
        }
    }

    /// A device announcing the given receive limits.
    pub fn device(params: SyncParams, initial_seq: u8) -> Self {
        Self {
            role: Role::Device,
            params,
            initial_seq,
            detect: DetectMode::Answer,
        }
    }
}

/// Coarse link state.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LinkState {
    /// Waiting for the peer's detect sequence.
    Detecting,
    /// Link synchronization in progress.
    Syncing,
    /// Link up: sessions may carry data.
    Connected,
    /// The link gave up. Create a new link to retry.
    Failed,
}

/// Something the caller should act on.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LinkEvent {
    /// Link synchronization finished; carries [`Link::params`].
    Connected(SyncParams),
    /// A session payload arrived in order.
    Data {
        /// Session identifier.
        session_id: u8,
        /// The payload.
        payload: Bytes,
    },
    /// The peer reset the link; synchronization restarts and in-flight data was discarded.
    PeerReset,
    /// The link failed and will not recover by itself.
    Failed(LinkFailure),
}

/// Why a link failed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum LinkFailure {
    /// A packet was retransmitted the maximum number of times without an acknowledgement.
    #[error("peer stopped acknowledging packets")]
    RetransmissionsExhausted,
    /// The peer never sent the iAP2 detect sequence.
    #[error("peer never sent the iAP2 detect sequence")]
    DetectTimeout,
    /// Link synchronization did not complete.
    #[error("link synchronization timed out")]
    SyncTimeout,
}

/// Errors from [`Link::send`].
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum SendError {
    /// The payload exceeds the negotiated maximum.
    #[error("payload of {len} bytes exceeds the negotiated maximum of {max}")]
    TooLarge {
        /// Payload length.
        len: usize,
        /// Maximum payload length.
        max: usize,
    },
    /// Session 0 is reserved for link control.
    #[error("session id 0 is reserved")]
    ReservedSession,
    /// The link has failed.
    #[error("the link has failed")]
    Failed,
}

#[derive(Debug)]
struct InFlight {
    seq: u8,
    session_id: u8,
    payload: Bytes,
    sent_at: Instant,
    transmissions: u32,
}

/// The iAP2 link state machine. See the module docs.
#[derive(Debug)]
pub struct Link {
    config: LinkConfig,
    state: LinkState,
    decoder: Decoder,
    /// Parameters that concluded synchronization: the device's SYN+ACK payload.
    params: Option<SyncParams>,
    /// The peer's parameters, which govern this end's transmissions.
    peer: Option<SyncParams>,
    /// Sequence number of the last packet this end sent (SYN or data).
    tx_last: u8,
    /// Last in-order sequence number received from the peer.
    rx_last: Option<u8>,
    ack_pending: bool,
    in_flight: VecDeque<InFlight>,
    pending: VecDeque<(u8, Bytes)>,
    out: VecDeque<Bytes>,
    events: VecDeque<LinkEvent>,
    handshake_deadline: Option<Instant>,
    detect_attempts: u32,
    syn_attempts: u32,
    /// Device role: the SYN+ACK we sent, kept for retransmission.
    syn_ack: Option<Packet>,
}

/// True if `a` comes at or after `b` in 8-bit sequence space (within half the space).
fn seq_at_or_after(a: u8, b: u8) -> bool {
    a.wrapping_sub(b) < 0x80
}

impl Link {
    /// Creates a link. Nothing is sent until [`Link::start`].
    pub fn new(config: LinkConfig) -> Self {
        let tx_last = config.initial_seq;
        Self {
            config,
            state: LinkState::Detecting,
            decoder: Decoder::new(),
            params: None,
            peer: None,
            tx_last,
            rx_last: None,
            ack_pending: false,
            in_flight: VecDeque::new(),
            pending: VecDeque::new(),
            out: VecDeque::new(),
            events: VecDeque::new(),
            handshake_deadline: None,
            detect_attempts: 0,
            syn_attempts: 0,
            syn_ack: None,
        }
    }

    /// Begins the handshake (accessory) or starts listening for one (device).
    pub fn start(&mut self, now: Instant) {
        if self.config.role != Role::Accessory || self.state != LinkState::Detecting {
            return;
        }
        match self.config.detect {
            DetectMode::Exchange => self.queue_detect(now),
            DetectMode::Immediate => {
                self.out.push_back(Bytes::from_static(&DETECT_SEQUENCE));
                self.queue_syn(now);
            }
            DetectMode::Answer => {}
        }
    }

    /// Current state.
    pub fn state(&self) -> LinkState {
        self.state
    }

    /// This end's role.
    pub fn role(&self) -> Role {
        self.config.role
    }

    /// The parameters that concluded synchronization (the device's SYN+ACK payload), once
    /// known: on the accessory these are the peer's parameters, on the device its own
    /// answer.
    pub fn params(&self) -> Option<&SyncParams> {
        self.params.as_ref()
    }

    /// The peer's link parameters, once received. They govern this end's transmissions.
    pub fn peer_params(&self) -> Option<&SyncParams> {
        self.peer.as_ref()
    }

    /// True when the link runs without acknowledgements or retransmission (see the module
    /// docs). Before the peer's parameters are known this reflects the local proposal.
    pub fn is_zero_ack(&self) -> bool {
        self.peer
            .as_ref()
            .unwrap_or(&self.config.params)
            .is_zero_ack()
    }

    /// Largest payload [`Link::send`] accepts: derived from the peer's maximum packet
    /// length once known, otherwise from the local parameters.
    pub fn max_payload_len(&self) -> usize {
        let packet_len = self
            .peer
            .as_ref()
            .map_or(self.config.params.max_packet_len, |p| p.max_packet_len);
        usize::from(packet_len)
            .saturating_sub(HEADER_LEN + 1)
            .min(MAX_PAYLOAD_LEN)
    }

    /// Queues a session payload. It is sent once the link is up and the window allows.
    pub fn send(&mut self, session_id: u8, payload: Bytes) -> Result<(), SendError> {
        if self.state == LinkState::Failed {
            return Err(SendError::Failed);
        }
        if session_id == 0 {
            return Err(SendError::ReservedSession);
        }
        let max = self.max_payload_len();
        if payload.len() > max {
            return Err(SendError::TooLarge {
                len: payload.len(),
                max,
            });
        }
        self.pending.push_back((session_id, payload));
        Ok(())
    }

    /// Feeds bytes received from the transport.
    pub fn handle_input(&mut self, data: &[u8], now: Instant) {
        self.decoder.extend(data);
        while let Some(frame) = self.decoder.next_frame() {
            match frame {
                Frame::Detect => self.on_detect(now),
                Frame::Packet(packet) => self.on_packet(packet, now),
            }
        }
    }

    /// Next chunk of bytes to write to the transport.
    pub fn poll_transmit(&mut self, now: Instant) -> Option<Bytes> {
        if let Some(bytes) = self.out.pop_front() {
            return Some(bytes);
        }
        if self.state != LinkState::Connected {
            return None;
        }
        let zero_ack = self.is_zero_ack();
        if (zero_ack || self.in_flight.len() < self.window())
            && let Some((session_id, payload)) = self.pending.pop_front()
        {
            let seq = self.tx_last.wrapping_add(1);
            self.tx_last = seq;
            let entry = InFlight {
                seq,
                session_id,
                payload,
                sent_at: now,
                transmissions: 1,
            };
            let bytes = self.encode_data(&entry);
            if !zero_ack {
                self.in_flight.push_back(entry);
            }
            self.ack_pending = false;
            return Some(bytes);
        }
        if self.ack_pending {
            self.ack_pending = false;
            if !zero_ack {
                return Some(self.encode_control(Control::ACK, Bytes::new()));
            }
        }
        None
    }

    /// Next event for the caller.
    pub fn poll_event(&mut self) -> Option<LinkEvent> {
        self.events.pop_front()
    }

    /// When [`Link::handle_timeout`] should next be called.
    pub fn poll_timeout(&self) -> Option<Instant> {
        match self.state {
            LinkState::Failed => None,
            LinkState::Connected => {
                if self.is_zero_ack() {
                    return None;
                }
                let rto = self.retransmit_timeout();
                self.in_flight.front().map(|entry| entry.sent_at + rto)
            }
            LinkState::Detecting | LinkState::Syncing => self.handshake_deadline,
        }
    }

    /// Runs timers: retransmissions and handshake retries.
    pub fn handle_timeout(&mut self, now: Instant) {
        match self.state {
            LinkState::Failed => {}
            LinkState::Connected => {
                if !self.is_zero_ack() {
                    self.retransmit_if_due(now);
                }
            }
            LinkState::Detecting | LinkState::Syncing => {
                let Some(deadline) = self.handshake_deadline else {
                    return;
                };
                if now < deadline {
                    return;
                }
                match (self.state, self.config.role) {
                    (LinkState::Detecting, Role::Accessory) => {
                        if self.detect_attempts >= MAX_DETECT_ATTEMPTS {
                            self.fail(LinkFailure::DetectTimeout);
                        } else {
                            self.queue_detect(now);
                        }
                    }
                    (LinkState::Syncing, Role::Accessory) => {
                        if self.syn_attempts >= MAX_SYN_ATTEMPTS {
                            self.fail(LinkFailure::SyncTimeout);
                        } else {
                            self.queue_syn(now);
                        }
                    }
                    (LinkState::Syncing, Role::Device) => {
                        if self.syn_attempts >= MAX_SYN_ATTEMPTS {
                            self.fail(LinkFailure::SyncTimeout);
                        } else if let Some(packet) = self.syn_ack.clone() {
                            self.syn_attempts += 1;
                            self.handshake_deadline = Some(now + SYN_RETRY_INTERVAL);
                            self.push_packet(&packet);
                        }
                    }
                    (LinkState::Detecting, Role::Device)
                    | (LinkState::Connected | LinkState::Failed, _) => {}
                }
            }
        }
    }

    fn on_detect(&mut self, now: Instant) {
        trace!("iAP2 detect sequence received");
        match self.config.role {
            Role::Device => self.out.push_back(Bytes::from_static(&DETECT_SEQUENCE)),
            Role::Accessory => match self.state {
                LinkState::Detecting => {
                    if self.config.detect == DetectMode::Answer {
                        self.out.push_back(Bytes::from_static(&DETECT_SEQUENCE));
                    }
                    self.queue_syn(now);
                }
                // Repeats of the peer's detect sequence (answers to our earlier ones) are
                // expected while syncing. Once connected, a lone detect sequence is not
                // allowed to tear down a working link; a peer that really restarts sends
                // RST or SYN, which are handled.
                LinkState::Syncing | LinkState::Connected | LinkState::Failed => {}
            },
        }
    }

    fn on_packet(&mut self, packet: Packet, now: Instant) {
        trace!(
            control = packet.control.bits(),
            seq = packet.seq,
            ack = packet.ack,
            session = packet.session_id,
            len = packet.payload.len(),
            "rx packet"
        );
        if self.state == LinkState::Failed {
            return;
        }
        if packet.control.contains(Control::RST) {
            self.on_reset(now);
            return;
        }
        if packet.control.contains(Control::SYN) {
            match self.config.role {
                Role::Accessory => self.on_syn_as_accessory(&packet, now),
                Role::Device => self.on_syn_as_device(&packet, now),
            }
            return;
        }
        match self.state {
            LinkState::Syncing => {
                // The handshake completes when the peer acknowledges our SYN (accessory) or
                // SYN+ACK (device). The accessory also needs the peer's parameters, which
                // arrive in its SYN.
                let acks_our_syn =
                    packet.control.contains(Control::ACK) && packet.ack == self.tx_last;
                let have_peer_params = self.config.role == Role::Device || self.peer.is_some();
                if acks_our_syn && have_peer_params {
                    self.connect();
                    // An ACK that already carries data is processed below.
                } else {
                    return;
                }
            }
            LinkState::Connected => {}
            LinkState::Detecting | LinkState::Failed => return,
        }
        if packet.control.contains(Control::ACK) {
            self.on_ack(packet.ack);
        }
        if packet.control.contains(Control::EAK) {
            // The peer is missing packets after `ack`: resend what is still outstanding now
            // rather than waiting for the timer.
            self.retransmit_all(now);
        }
        if !packet.payload.is_empty() && !packet.control.contains(Control::EAK) {
            self.on_data(packet);
        }
    }

    fn decode_peer_params(packet: &Packet) -> Option<SyncParams> {
        match SyncParams::decode(&packet.payload) {
            Ok(params) if params.version != LINK_VERSION => {
                warn!(
                    version = params.version,
                    "ignoring SYN with unknown link version"
                );
                None
            }
            Ok(params) if usize::from(params.max_packet_len) < MIN_PEER_PACKET_LEN => {
                // Nothing could ever be sent to this peer.
                warn!(
                    max_packet_len = params.max_packet_len,
                    "ignoring SYN whose maximum packet length leaves no room for a payload"
                );
                None
            }
            Ok(params) => Some(params),
            Err(err) => {
                warn!(%err, "ignoring SYN with malformed parameters");
                None
            }
        }
    }

    fn on_syn_as_accessory(&mut self, packet: &Packet, now: Instant) {
        let is_syn_ack = packet.control.contains(Control::ACK);
        if self.state == LinkState::Connected && is_syn_ack {
            // A retransmitted SYN+ACK: our ACK was lost. Acknowledge again.
            trace!("duplicate SYN+ACK; re-acknowledging");
            self.out
                .push_back(self.encode_control(Control::ACK, Bytes::new()));
            return;
        }
        let Some(params) = Self::decode_peer_params(packet) else {
            return;
        };
        if self.state == LinkState::Connected {
            // A fresh SYN from the peer: it restarted the link.
            debug!("peer sent SYN while connected; resynchronizing");
            self.reset_session_state();
            self.syn_attempts = 0;
            self.events.push_back(LinkEvent::PeerReset);
            self.state = LinkState::Detecting;
        }
        if is_syn_ack {
            if self.state == LinkState::Syncing && packet.ack == self.tx_last {
                self.rx_last = Some(packet.seq);
                self.peer = Some(params.clone());
                self.params = Some(params);
                self.out
                    .push_back(self.encode_control(Control::ACK, Bytes::new()));
                self.connect();
            } else if self.state == LinkState::Detecting {
                // The peer is evidently there; propose our parameters.
                self.queue_syn(now);
            } else {
                debug!(ack = packet.ack, expected = self.tx_last, "stale SYN+ACK");
            }
            return;
        }
        // A SYN from the peer before the link is up: adopt its parameters, acknowledge it,
        // and make sure our own SYN is out. The link comes up when the peer acknowledges
        // our SYN.
        debug!("peer sent SYN; adopting its parameters");
        if self.state == LinkState::Detecting {
            self.queue_syn(now);
        }
        self.rx_last = Some(packet.seq);
        self.peer = Some(params.clone());
        self.params = Some(params);
        self.out
            .push_back(self.encode_control(Control::ACK, Bytes::new()));
    }

    fn on_syn_as_device(&mut self, packet: &Packet, now: Instant) {
        if packet.control.contains(Control::ACK) {
            trace!("device ignoring SYN+ACK");
            return;
        }
        let Some(proposal) = Self::decode_peer_params(packet) else {
            return;
        };
        if self.state == LinkState::Connected {
            // The accessory restarted synchronization.
            self.reset_session_state();
            self.events.push_back(LinkEvent::PeerReset);
        }
        let answer = self.answer(&proposal);
        self.rx_last = Some(packet.seq);
        self.tx_last = self.config.initial_seq;
        let reply = Packet {
            control: Control::SYN | Control::ACK,
            seq: self.tx_last,
            ack: packet.seq,
            session_id: 0,
            payload: answer.encode(),
        };
        self.peer = Some(proposal);
        self.params = Some(answer);
        self.state = LinkState::Syncing;
        self.syn_attempts = 1;
        self.handshake_deadline = Some(now + SYN_RETRY_INTERVAL);
        self.push_packet(&reply);
        self.syn_ack = Some(reply);
    }

    /// Device side: the SYN+ACK payload. Announces this end's receive limits and echoes the
    /// accessory's timers and sessions, as iPhones are reported to do.
    fn answer(&self, proposal: &SyncParams) -> SyncParams {
        let limits = &self.config.params;
        SyncParams {
            version: limits.version,
            max_outstanding_packets: limits.max_outstanding_packets.max(1),
            max_packet_len: limits.max_packet_len,
            ..proposal.clone()
        }
    }

    fn on_reset(&mut self, now: Instant) {
        debug!("peer reset the link");
        let was_connected = self.state == LinkState::Connected;
        self.reset_session_state();
        self.events.push_back(LinkEvent::PeerReset);
        match self.config.role {
            Role::Accessory => {
                // A working link that is reset gets a fresh handshake. A reset during the
                // handshake is a SYN the peer did not take: it counts, so a peer that
                // answers every SYN with RST does not keep the link syncing forever.
                if was_connected {
                    self.syn_attempts = 0;
                } else if self.syn_attempts >= MAX_SYN_ATTEMPTS {
                    self.fail(LinkFailure::SyncTimeout);
                    return;
                }
                self.queue_syn(now);
            }
            Role::Device => {
                self.state = LinkState::Detecting;
                self.handshake_deadline = None;
            }
        }
    }

    fn on_ack(&mut self, ack: u8) {
        let outstanding = self.in_flight.len();
        while let Some(front) = self.in_flight.front() {
            if seq_at_or_after(ack, front.seq) {
                self.in_flight.pop_front();
            } else {
                break;
            }
        }
        if self.in_flight.len() < outstanding {
            // Progress. Every retransmission round resends the whole window, so packets
            // queued behind a lost one are resent with it; their budget counts rounds
            // without progress, not resends caused by an earlier packet.
            for entry in &mut self.in_flight {
                entry.transmissions = 1;
            }
        }
    }

    fn on_data(&mut self, packet: Packet) {
        let expected = self.rx_last.map_or(packet.seq, |last| last.wrapping_add(1));
        let in_order = packet.seq == expected;
        if self.is_zero_ack() {
            // Nothing is retransmitted in this profile, so waiting for a missing packet
            // would stall forever: accept anything ahead of the last packet and drop only
            // duplicates. The tunnel is reliable, so a gap means the peer skipped a PSN.
            let ahead = self
                .rx_last
                .is_none_or(|last| seq_at_or_after(packet.seq, last) && packet.seq != last);
            if !ahead {
                trace!(seq = packet.seq, "duplicate packet dropped");
                return;
            }
            if !in_order {
                warn!(seq = packet.seq, expected, "sequence gap on zero-ACK link");
            }
        } else if !in_order {
            // Duplicate (our ACK was lost) or a gap (a packet was lost): re-acknowledge the
            // last in-order packet so the peer retransmits from there.
            trace!(seq = packet.seq, expected, "out-of-order packet dropped");
            self.ack_pending = true;
            return;
        }
        self.rx_last = Some(packet.seq);
        self.ack_pending = true;
        self.events.push_back(LinkEvent::Data {
            session_id: packet.session_id,
            payload: packet.payload,
        });
    }

    fn connect(&mut self) {
        self.state = LinkState::Connected;
        self.handshake_deadline = None;
        self.syn_ack = None;
        let params = self
            .params
            .clone()
            .unwrap_or_else(|| self.config.params.clone());
        debug!(
            ?params,
            zero_ack = self.is_zero_ack(),
            "iAP2 link connected"
        );
        self.events.push_back(LinkEvent::Connected(params));
    }

    fn queue_detect(&mut self, now: Instant) {
        self.detect_attempts += 1;
        self.handshake_deadline = Some(now + DETECT_RETRY_INTERVAL);
        self.out.push_back(Bytes::from_static(&DETECT_SEQUENCE));
    }

    fn queue_syn(&mut self, now: Instant) {
        self.state = LinkState::Syncing;
        self.syn_attempts += 1;
        self.handshake_deadline = Some(now + SYN_RETRY_INTERVAL);
        self.tx_last = self.config.initial_seq;
        let packet = Packet {
            control: Control::SYN,
            seq: self.tx_last,
            ack: self.rx_last.unwrap_or(0),
            session_id: 0,
            payload: self.config.params.encode(),
        };
        self.push_packet(&packet);
    }

    fn reset_session_state(&mut self) {
        self.params = None;
        self.peer = None;
        self.rx_last = None;
        self.ack_pending = false;
        self.in_flight.clear();
        self.pending.clear();
        self.state = LinkState::Syncing;
    }

    /// Transmit window: the peer's maximum outstanding packets, clamped to 1..=127.
    fn window(&self) -> usize {
        usize::from(
            self.peer
                .as_ref()
                .map_or(1, |p| p.max_outstanding_packets)
                .clamp(1, MAX_WINDOW),
        )
    }

    /// The parameters timers come from: the peer's once known, else the local proposal.
    fn timer_params(&self) -> &SyncParams {
        self.peer.as_ref().unwrap_or(&self.config.params)
    }

    fn retransmit_timeout(&self) -> Duration {
        let ms = self.timer_params().retransmit_timeout_ms;
        Duration::from_millis(u64::from(ms.max(1)))
    }

    fn retransmit_if_due(&mut self, now: Instant) {
        let rto = self.retransmit_timeout();
        if self
            .in_flight
            .front()
            .is_some_and(|entry| entry.sent_at + rto <= now)
        {
            self.retransmit_all(now);
        }
    }

    fn retransmit_all(&mut self, now: Instant) {
        let max = self.timer_params().max_retransmissions;
        let mut packets = Vec::with_capacity(self.in_flight.len());
        for entry in &mut self.in_flight {
            if entry.transmissions > u32::from(max) {
                packets.clear();
                break;
            }
            entry.transmissions += 1;
            entry.sent_at = now;
            packets.push((entry.seq, entry.session_id, entry.payload.clone()));
        }
        if packets.is_empty() {
            if !self.in_flight.is_empty() {
                self.fail(LinkFailure::RetransmissionsExhausted);
            }
            // Nothing resent, so nothing carried a pending acknowledgement.
            return;
        }
        for (seq, session_id, payload) in packets {
            trace!(seq, "retransmitting");
            let packet = Packet {
                control: Control::ACK,
                seq,
                ack: self.rx_last.unwrap_or(0),
                session_id,
                payload,
            };
            self.push_packet(&packet);
        }
        self.ack_pending = false;
    }

    /// Gives up: nothing more goes out, also not what is still queued (an input can queue
    /// bytes, such as a retransmission, ahead of the packet that makes the link fail).
    fn fail(&mut self, reason: LinkFailure) {
        warn!(%reason, "iAP2 link failed");
        self.state = LinkState::Failed;
        self.out.clear();
        self.in_flight.clear();
        self.pending.clear();
        self.handshake_deadline = None;
        self.events.push_back(LinkEvent::Failed(reason));
    }

    fn encode_data(&self, entry: &InFlight) -> Bytes {
        let packet = Packet {
            control: Control::ACK,
            seq: entry.seq,
            ack: self.rx_last.unwrap_or(0),
            session_id: entry.session_id,
            payload: entry.payload.clone(),
        };
        encode_checked(&packet)
    }

    fn encode_control(&self, control: Control, payload: Bytes) -> Bytes {
        let packet = Packet {
            control,
            seq: self.tx_last,
            ack: self.rx_last.unwrap_or(0),
            session_id: 0,
            payload,
        };
        encode_checked(&packet)
    }

    fn push_packet(&mut self, packet: &Packet) {
        self.out.push_back(encode_checked(packet));
    }
}

/// Encodes a packet whose payload length was validated on entry.
fn encode_checked(packet: &Packet) -> Bytes {
    match packet.encode() {
        Ok(bytes) => bytes,
        // Unreachable: `Link::send` bounds payloads by the negotiated maximum, which is
        // itself below the 16-bit limit, and control payloads are tiny.
        Err(err) => unreachable!("validated payload failed to encode: {err}"),
    }
}

#[cfg(test)]
mod tests;
