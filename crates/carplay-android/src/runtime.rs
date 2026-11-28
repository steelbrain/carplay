//! The receiver at run time: the CarPlay server, the iAP2 accessory on the app's Bluetooth
//! connections and in the session, and the routing of each session's video, audio, input
//! and metadata to the app.
//!
//! This is the Android counterpart of `crates/carplay/src/app.rs` and `media.rs`. The
//! differences come from the platform: the app creates the Wi-Fi network, owns the Bluetooth
//! sockets and advertises with `NsdManager`, so those arrive here as [`Input`]s and leave as
//! [`Output`]s; the control port listens on every interface and serves only the access
//! point's addresses (and loopback), because an app cannot bind to an interface.

use std::collections::{HashMap, HashSet};
use std::net::{IpAddr, SocketAddr};
use std::path::Path;
use std::sync::Arc;
use std::time::{Duration, Instant};

use anyhow::{Context as _, Result};
use bytes::Bytes;
use carplay_airplay::info::{MacAddress, ReceiverInfo};
use carplay_airplay::invite;
use carplay_airplay::knob::{KnobKey, KnobLayout, KnobMapper, KnobOutput};
use carplay_airplay::playback::PlaybackClock;
use carplay_airplay::session::{SessionEvent, SessionHandle, SessionId, StreamId};
use carplay_airplay::{PAIRING_GRACE, PairingWindow, Receiver as Server, ReceiverServices, hid};
use carplay_iap2::shared_network::{ConnectionWatch, Origin, SharedNetwork};
use carplay_mfi::{Coprocessor, SoftwareCoprocessor};
use serde_json::{Map, Value, json};
use tokio::sync::{mpsc, watch};
use tracing::{debug, info, warn};

use crate::audio;
use crate::config::Config;
use crate::iap2::{self, Ended, Iap2Setup, Note};
use crate::input::{Fingers, Key, TouchInput};
use crate::output::{Event, Output, Sink};
use crate::shared::SharedRequest;
use crate::state::State;
use crate::video::{self, DecoderConfig};
use carplay_metadata::metadata::{self, Metadata};

/// Sleeps until `at`, or forever without one (timers that are not always set).
async fn sleep_until_or_never(at: Option<Instant>) {
    match at {
        Some(at) => tokio::time::sleep_until(at.into()).await,
        None => std::future::pending().await,
    }
}

/// How often to ask the app to dial known iPhones while idle.
const RECONNECT_INTERVAL: Duration = Duration::from_secs(15);
/// After Disconnect on the home screen: how long the receiver neither calls the phone nor
/// invites it back (as the Linux receiver).
const DISCONNECT_HOLD_OFF: Duration = Duration::from_secs(120);
/// Invites to a phone that advertised `_carplay-ctrl._tcp`, and the gap between them.
const INVITE_ATTEMPTS: u32 = 5;
const INVITE_GAP: Duration = Duration::from_secs(2);
/// At most one key-frame request per this interval after dropped frames.
const KEY_FRAME_BACKOFF: Duration = Duration::from_secs(1);
/// Metadata updates are passed on at most this often.
const METADATA_INTERVAL: Duration = Duration::from_millis(250);
/// `modesChanged` entity values.
const ENTITY_CONTROLLER: i64 = 1;
const ENTITY_ACCESSORY: i64 = 2;

/// Something the app tells the running receiver.
#[derive(Debug)]
pub enum Input {
    /// An RFCOMM connection to an iPhone opened (incoming or dialed).
    BluetoothOpened {
        /// The app's ID for the connection.
        conn: u64,
        /// The phone's Bluetooth address.
        peer: String,
    },
    /// Bytes read from a connection.
    BluetoothData {
        /// Connection ID.
        conn: u64,
        /// Data.
        data: Bytes,
    },
    /// A connection closed.
    BluetoothClosed {
        /// Connection ID.
        conn: u64,
    },
    /// An iPhone advertised `_carplay-ctrl._tcp` at these addresses: invite it.
    PhoneFound {
        /// Addresses with the port (IPv6 link-local ones scoped).
        addrs: Vec<SocketAddr>,
    },
    /// A finger moved on the CarPlay view.
    Touch(TouchInput),
    /// A button pressed and released at once (media keys, Siri).
    Key(Key),
    /// A key that plays the CarPlay knob went down or up (D-pad, select, back, menu,
    /// channel keys).
    Knob {
        /// The knob key.
        key: KnobKey,
        /// Down or up.
        down: bool,
    },
    /// The CarPlay screen lost the keys (another window has them): let go of held knob keys.
    KnobRelease,
    /// Captured microphone audio for a stream: 16-bit little-endian PCM, or one 20 ms Opus
    /// packet, as the stream's `MicOpen` asked.
    Microphone {
        /// Stream ID.
        stream: u64,
        /// PCM samples or the Opus packet.
        data: Vec<u8>,
    },
    /// The user is back from the host screen: give the screen to the phone again.
    ReturnToCarPlay,
    /// The video surface changed; the decoder needs a key frame.
    RequestKeyFrame,
    /// Switch the phone's appearance.
    NightMode(bool),
    /// Forget one phone (its entry and its CarPlay pairing), ending its session first.
    ForgetPhone(String),
    /// Disconnect on the home screen: end the session, and leave the phone alone for a while.
    Disconnect,
    /// Shared-network mode: the user typed the network's name or password, or chose to go
    /// on without the password, after the phone did not give them.
    SharedSettings {
        /// The network's name (empty: not set).
        ssid: String,
        /// Its password (empty: not set).
        passphrase: String,
        /// Go on without the password.
        passphrase_skipped: bool,
    },
    /// Stop.
    Stop,
}

/// A running receiver. Dropping it stops everything in the background; [`Receiver::stop`]
/// waits for the session to close first.
#[derive(Debug)]
pub struct Receiver {
    inputs: mpsc::UnboundedSender<Input>,
    runtime: Option<tokio::runtime::Runtime>,
    main: Option<tokio::task::JoinHandle<()>>,
    port: u16,
    playback: Arc<PlaybackClock>,
    /// While iPhones with no CarPlay pairing may pair: the app's pairing window.
    pairing: PairingWindow,
}

impl Receiver {
    /// Starts the receiver with the identity embedded at build time. `state_dir` holds the
    /// pairing state; `sink` receives what the app must do.
    pub fn start(config: &Config, state_dir: &Path, sink: Arc<dyn Sink>) -> Result<Self> {
        let identity =
            carplay_mfi::embedded::identity().context("loading the embedded MFi identity")?;
        info!(
            common_name = identity.common_name(),
            source = carplay_mfi::embedded::SOURCE.describe(),
            "MFi identity loaded"
        );
        if carplay_mfi::embedded::SOURCE == carplay_mfi::embedded::EmbeddedSource::Development {
            warn!(
                "this build carries the development identity: iPhones will refuse MFi \
                 authentication; build with a licensed identity"
            );
        }
        Self::start_with(
            config,
            state_dir,
            sink,
            Arc::new(SoftwareCoprocessor::new(identity)),
        )
    }

    /// [`Receiver::start`] with a given coprocessor.
    pub fn start_with(
        config: &Config,
        state_dir: &Path,
        sink: Arc<dyn Sink>,
        coprocessor: Arc<dyn Coprocessor>,
    ) -> Result<Self> {
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .thread_name("carplay")
            .enable_all()
            .build()
            .context("starting the async runtime")?;
        let state = Arc::new(State::open(state_dir)?);
        let accessory = Arc::new(state.accessory_identity());
        let stored_id = state
            .device_id()
            .parse::<MacAddress>()
            .unwrap_or(MacAddress([2, 0, 0, 0, 0, 1]));
        let device_id = config.device_id(stored_id);
        let (bluetooth, bluetooth_kind) = state.bluetooth_address(config.bluetooth_mac())?;
        if let Some(real) = config.bluetooth_mac()
            && real != bluetooth
        {
            info!(
                real = %real,
                "this device's Bluetooth address is known now, but a phone has paired with \
                 the stored one; keeping it (forget the paired phones to switch)"
            );
        }
        info!(
            address = %bluetooth,
            kind = bluetooth_kind.as_str(),
            "bluetooth address: {}",
            bluetooth_kind.as_str()
        );
        let info = config.receiver_info(&accessory, device_id, bluetooth)?;
        info!(
            pairing_id = accessory.pairing_id(),
            paired_phones = state.paired_count(),
            device_id = %device_id,
            width = info.display.width_pixels,
            height = info.display.height_pixels,
            width_mm = info.display.width_mm,
            height_mm = info.display.height_mm,
            "receiver identity"
        );

        let guard = runtime.enter();
        let pairing = PairingWindow::default();
        let (server, session_events) = Server::bind(
            ReceiverServices {
                info: info.clone(),
                identity: accessory,
                store: state.clone(),
                coprocessor: coprocessor.clone(),
                pairing: pairing.clone(),
            },
            config.port,
        )
        .with_context(|| format!("listening on port {}", config.port))?;
        let port = server.local_addr().context("control port")?.port();
        let playback = server.playback_clock();
        let served: Vec<IpAddr> = config
            .network
            .as_ref()
            .map(|n| n.addresses.clone())
            .unwrap_or_default();
        let server = server.with_accept_filter(move |local| {
            local.ip().is_loopback() || served.contains(&local.ip())
        });

        let metadata = Metadata::new();
        metadata.set(
            "receiver",
            json!({
                "name": config.name,
                "width": info.display.width_pixels,
                "height": info.display.height_pixels,
                "widthMm": info.display.width_mm,
                "heightMm": info.display.height_mm,
                "hostApp": info.oem_app.as_ref().map(|app| app.label.clone()),
                "identity": carplay_mfi::embedded::SOURCE.describe(),
                "bluetoothAddress": bluetooth.to_string(),
                "bluetoothAddressKind": bluetooth_kind.as_str(),
            }),
        );
        let (sessions_started, sessions) = watch::channel(0u64);
        let iap2_setup = if let Some(network) = &config.network {
            Some(Arc::new(Iap2Setup::new(
                &info,
                bluetooth.0,
                iap2::AccessPoint {
                    ssid: &network.ssid,
                    passphrase: &network.passphrase,
                    channel: network.channel,
                    security: network.security.into(),
                    addresses: network.addresses.clone(),
                    ask: network
                        .ask_phone
                        .as_ref()
                        .map(SharedRequest::device_wifi_request),
                },
                port,
                coprocessor,
                state.clone(),
                sessions,
                metadata.clone(),
            )?))
        } else {
            warn!(
                "no Wi-Fi network: phones can be served on loopback only, and Bluetooth \
                 connections are closed"
            );
            None
        };

        let (inputs, inputs_rx) = mpsc::unbounded_channel();
        let main = Main {
            server: Some(tokio::spawn(server.serve())),
            sink: sink.clone(),
            state,
            metadata: metadata.clone(),
            night_mode: info.night_mode,
            info,
            microphone: config.microphone,
            knob_layout: config.knob_layout.into(),
            connection_watch: config
                .network
                .as_ref()
                .filter(|n| n.shared && !n.ssid.is_empty())
                .map(|n| ConnectionWatch::new(n.ssid.clone())),
            shared_request: config.network.as_ref().and_then(|n| n.ask_phone.clone()),
            network_problem: None,
            unshared: Unshared::default(),
            iap2_setup,
            sessions_started,
            session: None,
            others: HashMap::new(),
            tunnel: None,
            links: HashMap::new(),
            last_invite: None,
            last_status: None,
            hold_off: None,
            pairing: pairing.clone(),
        };
        sink.send(Output::Event(Event::Advertise {
            name: config.name.clone(),
            port,
            txt: main.info.txt_record(),
        }));
        let forward = tokio::spawn(forward_metadata(metadata.subscribe(), sink.clone()));
        let artwork = tokio::spawn(forward_artwork(metadata.artwork(), sink));
        let main = tokio::spawn(async move {
            main.run(session_events, inputs_rx).await;
            forward.abort();
            artwork.abort();
        });
        drop(guard);
        info!(port, "receiver started");
        Ok(Self {
            inputs,
            runtime: Some(runtime),
            main: Some(main),
            port,
            playback,
            pairing,
        })
    }

    /// The control port.
    pub fn port(&self) -> u16 {
        self.port
    }

    /// The app's pairing window ("Pair a new iPhone") opened or closed. iPhones with no
    /// CarPlay pairing may pair only while it is open, and for
    /// [`carplay_airplay::PAIRING_GRACE`] after: it closes once the new phone has identified
    /// over Bluetooth, before the phone pairs over Wi-Fi. Anyone who reaches the control port
    /// knows the fixed setup code.
    pub fn set_pairing_open(&self, open: bool) {
        self.pairing.set_open(open);
    }

    /// Where the app's audio output records what each stream plays, for the phone's
    /// `POST /feedback` ([`crate::playout::Playouts::set_clock`]).
    pub fn playback_clock(&self) -> Arc<PlaybackClock> {
        self.playback.clone()
    }

    /// Passes an input to the receiver.
    pub fn send(&self, input: Input) {
        // A closed channel means the receiver already stopped.
        let _ = self.inputs.send(input);
    }

    /// Stops: closes the session, tells the app to close what it opened for the receiver,
    /// and shuts the runtime down. Must not be called from inside the runtime.
    pub fn stop(mut self) {
        self.send(Input::Stop);
        if let (Some(runtime), Some(main)) = (self.runtime.take(), self.main.take()) {
            let _ = runtime
                .block_on(async { tokio::time::timeout(Duration::from_secs(5), main).await });
            runtime.shutdown_timeout(Duration::from_secs(2));
        }
        info!("receiver stopped");
    }
}

impl Drop for Receiver {
    fn drop(&mut self) {
        let _ = self.inputs.send(Input::Stop);
        if let Some(runtime) = self.runtime.take() {
            runtime.shutdown_background();
        }
    }
}

async fn forward_metadata(mut snapshots: watch::Receiver<Arc<str>>, sink: Arc<dyn Sink>) {
    loop {
        let json = snapshots.borrow_and_update().clone();
        sink.send(Output::Event(Event::Metadata { json }));
        tokio::time::sleep(METADATA_INTERVAL).await;
        if snapshots.changed().await.is_err() {
            return;
        }
    }
}

/// The artwork now (none at start, which clears what the app kept from an earlier start), then
/// each change.
async fn forward_artwork(
    mut artwork: watch::Receiver<Option<metadata::Artwork>>,
    sink: Arc<dyn Sink>,
) {
    loop {
        let data = artwork.borrow_and_update().as_ref().map(|a| a.data.clone());
        sink.send(Output::Artwork(data));
        if artwork.changed().await.is_err() {
            return;
        }
    }
}

/// The session the screen belongs to.
struct Current {
    id: SessionId,
    handle: SessionHandle,
    peer: SocketAddr,
    /// It set up CarPlay (session SETUP, [`SessionEvent::Phone`]): the server lets one
    /// session at a time do that, so this one keeps the screen until it ends.
    set_up: bool,
    fingers: Fingers,
    /// Length prefix size of the video access units (from the last configuration).
    nal_length_size: Option<u8>,
    /// Microphone streams and how each is sent.
    mics: HashMap<u64, audio::MicFormat>,
    /// Open audio streams that carry PCM (their packets are byte-swapped).
    pcm_streams: HashSet<u64>,
    /// The user opened the host app: Android shows, the phone's video is dropped.
    host_screen: bool,
    /// The phone confirmed it gave the screen up (so a later report that it owns the
    /// screen means it took it back).
    host_screen_confirmed: bool,
    last_key_frame_request: Option<Instant>,
    phone: Option<String>,
    /// The phone's Bluetooth address, upper case.
    address: Option<String>,
    /// Its CarPlay pairing identifier from pair-verify.
    controller: Option<String>,
    /// Remote and keyboard keys as knob reports.
    knob: KnobMapper,
}

/// Another open connection to the CarPlay server (another phone, a device probing the
/// network): it takes the screen only once it sets up CarPlay itself.
struct Other {
    handle: SessionHandle,
    peer: SocketAddr,
    /// Its CarPlay pairing identifier from pair-verify.
    controller: Option<String>,
}

/// An iAP2 accessory on an RFCOMM connection the app holds.
struct Link {
    peer: String,
    inbound: mpsc::UnboundedSender<Bytes>,
    task: tokio::task::JoinHandle<()>,
    phone: Option<String>,
    asked_to_start: bool,
    /// The phone was not among the known ones when the link opened: it has just paired.
    new_phone: bool,
}

impl Drop for Link {
    fn drop(&mut self) {
        self.task.abort();
    }
}

/// The iAP2 accessory running inside the current session's tunnel.
struct Tunnel {
    session: SessionId,
    inbound: mpsc::UnboundedSender<Bytes>,
    task: tokio::task::JoinHandle<()>,
}

impl Drop for Tunnel {
    fn drop(&mut self) {
        self.task.abort();
    }
}

/// A shared-network problem the app shows ([`Event::NetworkProblem`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum NetworkProblem {
    /// The iPhone was sent to the network and did not connect over it.
    NoConnection,
    /// No network can be handed to the iPhone: it did not name one that can be used, and
    /// Android shows none.
    NoNetwork,
}

/// Shared-network mode: the Bluetooth links whose phone was left with no network to join
/// (`Note::SharedNetwork(Err)`), until one can be handed over or they end.
#[derive(Debug, Default)]
struct Unshared {
    links: std::collections::BTreeSet<u64>,
}

impl Unshared {
    /// What the link `conn` chose: a network (`ok`), which every link now gets, or none.
    fn chose(&mut self, conn: u64, ok: bool) {
        if ok {
            self.links.clear();
        } else {
            self.links.insert(conn);
        }
    }

    /// The link `conn` ended: whether it was the last one left without a network.
    fn ended(&mut self, conn: u64) -> bool {
        self.links.remove(&conn) && self.links.is_empty()
    }
}

/// Internal notices from tasks to the loop.
enum Notice {
    LinkEnded(u64, Result<Ended>),
    Note(u64, Note),
}

struct Main {
    server: Option<tokio::task::JoinHandle<()>>,
    sink: Arc<dyn Sink>,
    state: Arc<State>,
    metadata: Metadata,
    info: ReceiverInfo,
    /// The appearance the app asked for last. `/info` gives every phone the one in
    /// [`Main::info`] (the start's), so a session that starts after a switch is told when it
    /// shows.
    night_mode: bool,
    microphone: bool,
    knob_layout: KnobLayout,
    /// On a shared network: waits for the iPhone after it was asked to start CarPlay.
    connection_watch: Option<ConnectionWatch>,
    /// The shared network's problem the app shows ([`Event::NetworkProblem`]), if any.
    network_problem: Option<NetworkProblem>,
    /// Shared-network mode: the Bluetooth links left with no network to hand their phone.
    unshared: Unshared,
    /// Shared-network mode, asking the phone: what Android shows of the network and what
    /// the user set.
    shared_request: Option<SharedRequest>,
    iap2_setup: Option<Arc<Iap2Setup>>,
    sessions_started: watch::Sender<u64>,
    session: Option<Current>,
    /// The other open connections.
    others: HashMap<SessionId, Other>,
    tunnel: Option<Tunnel>,
    links: HashMap<u64, Link>,
    last_invite: Option<Instant>,
    last_status: Option<Event>,
    /// Until when Disconnect keeps the receiver from calling or inviting phones.
    hold_off: Option<Instant>,
    /// While iPhones with no CarPlay pairing may pair.
    pairing: PairingWindow,
}

impl Main {
    async fn run(
        mut self,
        mut session_events: mpsc::UnboundedReceiver<SessionEvent>,
        mut inputs: mpsc::UnboundedReceiver<Input>,
    ) {
        let (notices_tx, mut notices) = mpsc::unbounded_channel::<Notice>();
        let mut reconnect = tokio::time::interval(RECONNECT_INTERVAL);
        reconnect.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        self.update_status();
        let reason = loop {
            tokio::select! {
                event = session_events.recv() => match event {
                    Some(event) => self.on_session_event(event),
                    None => break Some("the CarPlay server stopped".to_owned()),
                },
                input = inputs.recv() => match input {
                    Some(Input::Stop) | None => break None,
                    Some(input) => self.on_input(input, &notices_tx),
                },
                Some(notice) = notices.recv() => self.on_notice(notice),
                () = sleep_until_or_never(self.session.as_ref().and_then(|c| c.knob.poll_timeout())) => {
                    self.on_knob_timeout();
                }
                () = sleep_until_or_never(self.connection_watch.as_ref().and_then(ConnectionWatch::poll_timeout)) => {
                    self.on_connection_timeout();
                }
                _ = reconnect.tick() => self.dial_known_phones(),
            }
            self.update_status();
        };
        self.shut_down();
        if let Some(reason) = reason {
            warn!("{reason}");
            self.event(Event::Stopped { reason });
        }
    }

    fn event(&self, event: Event) {
        self.sink.send(Output::Event(event));
    }

    fn update_status(&mut self) {
        // Connected and unchanged, checked without building the status: this runs after every
        // video frame and audio packet.
        if let Some(current) = &self.session
            && let Some(Event::Status {
                phase: "connected",
                phone,
                address,
                ..
            }) = &self.last_status
            && *phone == current.phone
            && *address == current.address
        {
            return;
        }
        let status = if let Some(current) = &self.session {
            Event::Status {
                phase: "connected",
                phone: current.phone.clone(),
                address: current.address.clone(),
                new_phone: false,
            }
        } else if let Some(link) = self.links.values().find(|l| l.asked_to_start) {
            Event::Status {
                phase: "joining",
                phone: link.phone.clone(),
                address: Some(link.peer.to_ascii_uppercase()),
                new_phone: link.new_phone,
            }
        } else if let Some(link) = self.links.values().next() {
            Event::Status {
                phase: "bluetooth",
                phone: link.phone.clone(),
                address: Some(link.peer.to_ascii_uppercase()),
                new_phone: link.new_phone,
            }
        } else {
            Event::Status {
                phase: "waiting",
                phone: None,
                address: None,
                new_phone: false,
            }
        };
        if self.last_status.as_ref() != Some(&status) {
            self.last_status = Some(status.clone());
            self.event(status);
        }
    }

    fn shut_down(&mut self) {
        if let Some(current) = self.session.take() {
            current.handle.close();
            for stream in current.mics.keys() {
                self.event(Event::MicClose { stream: *stream });
            }
        }
        self.tunnel = None;
        if let Some(server) = self.server.take() {
            server.abort();
        }
        for (conn, _) in self.links.drain() {
            self.sink
                .send(Output::Event(Event::BluetoothClose { conn }));
        }
        self.event(Event::AudioClose { stream: None });
        self.event(Event::VideoStop);
    }

    fn is_current(&self, session: SessionId) -> bool {
        self.session.as_ref().is_some_and(|c| c.id == session)
    }

    /// Makes `session` the current one. The app stops what the previous one played; that
    /// connection stays open among the others.
    fn show(
        &mut self,
        session: SessionId,
        handle: SessionHandle,
        peer: SocketAddr,
        controller: Option<String>,
    ) {
        if let Some(old) = self.session.take() {
            for stream in old.mics.keys() {
                self.event(Event::MicClose { stream: *stream });
            }
            self.event(Event::AudioClose { stream: None });
            self.event(Event::VideoStop);
            self.others.insert(
                old.id,
                Other {
                    handle: old.handle,
                    peer: old.peer,
                    controller: old.controller,
                },
            );
        }
        let phone = self.links.values().find_map(|l| l.phone.clone());
        let address = self
            .links
            .values()
            .find(|l| l.asked_to_start)
            .or_else(|| self.links.values().next())
            .map(|l| l.peer.to_ascii_uppercase());
        // Sent once the session runs (after RECORD).
        if self.night_mode != self.info.night_mode {
            handle.set_night_mode(self.night_mode);
        }
        self.session = Some(Current {
            id: session,
            handle,
            peer,
            set_up: false,
            fingers: Fingers::default(),
            nal_length_size: None,
            mics: HashMap::new(),
            pcm_streams: HashSet::new(),
            host_screen: false,
            host_screen_confirmed: false,
            last_key_frame_request: None,
            phone,
            address,
            controller,
            knob: KnobMapper::new(self.knob_layout),
        });
    }

    /// Handles a session event; events of sessions other than the current one are ignored.
    /// A new connection becomes the current session unless the current one has set up
    /// CarPlay: the server refuses another session's SETUP until that one is gone, so a
    /// connection that opens meanwhile (another phone, a device probing the network) takes
    /// the screen only once it sets up CarPlay itself (as the Linux receiver does).
    #[allow(clippy::too_many_lines)]
    fn on_session_event(&mut self, event: SessionEvent) {
        let session = session_of(&event);
        let was_current = self.is_current(session);
        if let SessionEvent::Phone { session, .. } = &event
            && let Some(other) = self.others.remove(session)
        {
            info!(
                session = session.0,
                "another connection set up CarPlay; it takes the screen"
            );
            record_metadata(
                &self.metadata,
                &SessionEvent::Started {
                    session: *session,
                    handle: other.handle.clone(),
                    peer: other.peer,
                },
            );
            self.show(*session, other.handle, other.peer, other.controller);
        }
        let started_now = match &event {
            SessionEvent::Started { .. } => !self.session.as_ref().is_some_and(|c| c.set_up),
            _ => false,
        };
        // Only the current session shows in the metadata.
        if was_current || started_now || self.is_current(session) {
            record_metadata(&self.metadata, &event);
        }
        match event {
            SessionEvent::Started {
                session,
                handle,
                peer,
            } => {
                info!(session = session.0, %peer, "iPhone connected");
                if let Some(watch) = &mut self.connection_watch {
                    watch.connected();
                    if self.network_problem.take().is_some() {
                        self.event(Event::NetworkProblem {
                            message: None,
                            no_connection: false,
                        });
                    }
                }
                self.sessions_started.send_modify(|n| *n += 1);
                if started_now {
                    self.show(session, handle, peer, None);
                } else {
                    info!(
                        session = session.0,
                        "a connection opened during the session; the session keeps the screen"
                    );
                    self.others.insert(
                        session,
                        Other {
                            handle,
                            peer,
                            controller: None,
                        },
                    );
                }
            }
            // Only after pair-verify against a stored pairing.
            SessionEvent::Verified {
                session,
                controller,
            } => {
                if let Some(current) = self.session.as_mut().filter(|c| c.id == session) {
                    current.controller = Some(controller);
                } else if let Some(other) = self.others.get_mut(&session) {
                    other.controller = Some(controller);
                }
                self.link_pairing();
            }
            SessionEvent::Phone {
                session,
                info: phone,
            } => {
                info!(name = ?phone.name, model = ?phone.model, os = ?phone.os_version, "phone details");
                if let Some(bt) = &phone.device_id
                    && let Err(err) = self.state.remember_phone(bt, phone.name.as_deref())
                {
                    warn!("{err:#}");
                }
                if let Some(current) = self.session.as_mut().filter(|c| c.id == session) {
                    current.set_up = true;
                    if phone.name.is_some() {
                        current.phone.clone_from(&phone.name);
                    }
                    if let Some(bt) = &phone.device_id {
                        current.address = Some(bt.to_ascii_uppercase());
                    }
                }
                self.link_pairing();
                self.event(Event::Phones);
            }
            SessionEvent::VideoConfig {
                session,
                codec,
                record,
            } if self.is_current(session) => match DecoderConfig::from_record(codec, &record) {
                Ok(config) => {
                    info!(mime = config.mime, "video configuration");
                    if let Some(current) = &mut self.session {
                        current.nal_length_size = Some(config.nal_length_size);
                    }
                    self.sink.send(Output::VideoConfig {
                        config,
                        width: self.info.display.width_pixels,
                        height: self.info.display.height_pixels,
                    });
                }
                Err(err) => warn!(%err, "unusable video configuration"),
            },
            SessionEvent::VideoFrame {
                session,
                data,
                timestamp,
            } if self.is_current(session) => self.on_video_frame(data, timestamp),
            SessionEvent::VideoStopped { session } if self.is_current(session) => {
                self.event(Event::VideoStop);
            }
            SessionEvent::AudioStarted { session, stream } if self.is_current(session) => {
                match audio::playback(&stream) {
                    Some(open) => {
                        info!(
                            stream = stream.id.0,
                            audio_type = stream.audio_type,
                            mime = open.mime,
                            "audio stream"
                        );
                        if let Some(current) = &mut self.session {
                            if open.mime == audio::PCM_MIME {
                                current.pcm_streams.insert(stream.id.0);
                            } else {
                                current.pcm_streams.remove(&stream.id.0);
                            }
                        }
                        self.sink.send(Output::AudioOpen(open));
                    }
                    None => {
                        warn!(?stream.format, "unsupported audio format; the stream will be silent");
                    }
                }
                if stream.wants_microphone && audio::microphone_format(&stream).is_none() {
                    warn!(?stream.format, "the phone wants the microphone in a format this app cannot send");
                }
                // Opened with the microphone off too: the app then sends silence in the
                // negotiated format, as the phone expects an uplink on these streams.
                if let Some(format) = audio::microphone_format(&stream)
                    && let Some(current) = &mut self.session
                {
                    info!(
                        stream = stream.id.0,
                        codec = ?format.codec,
                        rate = format.sample_rate,
                        frames_per_packet = format.frames_per_packet,
                        capture = self.microphone,
                        "microphone opened"
                    );
                    current.mics.insert(stream.id.0, format);
                    self.sink.send(Output::Event(Event::MicOpen {
                        stream: stream.id.0,
                        codec: format.codec,
                        sample_rate: format.sample_rate,
                        channels: format.channels,
                        frames_per_packet: format.frames_per_packet,
                        bitrate: format.bitrate,
                        audio_type: stream.audio_type.clone(),
                    }));
                }
            }
            SessionEvent::Audio {
                session,
                stream,
                timestamp,
                payload,
            } if self.is_current(session) => {
                // PCM is the only format whose packets need converting.
                let pcm = self
                    .session
                    .as_ref()
                    .is_some_and(|c| c.pcm_streams.contains(&stream.0));
                let data = if pcm {
                    Bytes::from(audio::swap16(&payload))
                } else {
                    payload
                };
                self.sink.send(Output::Audio {
                    stream: stream.0,
                    data,
                    timestamp,
                });
            }
            SessionEvent::AudioStopped { session, stream } if self.is_current(session) => {
                self.event(Event::AudioClose {
                    stream: Some(stream.0),
                });
                if let Some(current) = &mut self.session
                    && {
                        current.pcm_streams.remove(&stream.0);
                        current.mics.remove(&stream.0).is_some()
                    }
                {
                    self.sink
                        .send(Output::Event(Event::MicClose { stream: stream.0 }));
                }
            }
            SessionEvent::DuckAudio {
                session,
                duration_ms,
                volume_db,
            } if self.is_current(session) => self.event(Event::Duck {
                gain: carplay_media::db_to_gain(clamp_db(volume_db)),
                ramp_ms: ramp_ms(duration_ms),
            }),
            SessionEvent::UnduckAudio {
                session,
                duration_ms,
            } if self.is_current(session) => self.event(Event::Duck {
                gain: 1.0,
                ramp_ms: ramp_ms(duration_ms),
            }),
            SessionEvent::ModesChanged { session, modes } if self.is_current(session) => {
                self.on_modes_changed(&modes);
            }
            SessionEvent::RequestUi { session, url } if self.is_current(session) => {
                self.open_host_screen(url.as_deref(), false);
            }
            // Only from the current session: it holds the server's one session, the only
            // connection whose phone commands the server passes on.
            SessionEvent::DisableBluetooth { session, device_id } if self.is_current(session) => {
                // The phone moves everything to Wi-Fi; Bluetooth would otherwise compete for
                // audio (HFP).
                info!(%device_id, "phone asked to drop Bluetooth");
                let wanted = device_id.to_ascii_uppercase();
                let conns: Vec<u64> = self
                    .links
                    .iter()
                    .filter(|(_, l)| l.peer.eq_ignore_ascii_case(&wanted))
                    .map(|(c, _)| *c)
                    .collect();
                for conn in conns {
                    self.links.remove(&conn);
                    self.event(Event::BluetoothClose { conn });
                    self.link_gone(conn);
                }
                self.event(Event::DisableBluetooth { address: wanted });
            }
            SessionEvent::Iap2TunnelOpened { session } if self.is_current(session) => {
                if let (Some(setup), Some(current)) = (&self.iap2_setup, &self.session) {
                    info!(
                        session = session.0,
                        "starting iAP2 over the CarPlay session"
                    );
                    let (inbound, rx) = mpsc::unbounded_channel();
                    let handle = current.handle.clone();
                    let setup = setup.clone();
                    let task = tokio::spawn(async move {
                        if let Err(err) = iap2::serve_tunnel(rx, handle, &setup).await {
                            warn!(session = session.0, "iAP2 over the session ended: {err:#}");
                        }
                    });
                    self.tunnel = Some(Tunnel {
                        session,
                        inbound,
                        task,
                    });
                }
            }
            SessionEvent::Iap2Data { session, data } => {
                if let Some(tunnel) = self.tunnel.as_ref().filter(|t| t.session == session) {
                    let _ = tunnel.inbound.send(data);
                }
            }
            SessionEvent::Iap2TunnelClosed { session } => {
                if self.tunnel.as_ref().is_some_and(|t| t.session == session) {
                    self.tunnel = None;
                }
            }
            SessionEvent::Ended { session, reason } => {
                info!(session = session.0, reason, "session ended");
                self.others.remove(&session);
                if self.tunnel.as_ref().is_some_and(|t| t.session == session) {
                    self.tunnel = None;
                }
                if self.is_current(session)
                    && let Some(current) = self.session.take()
                {
                    for stream in current.mics.keys() {
                        self.event(Event::MicClose { stream: *stream });
                    }
                    self.event(Event::AudioClose { stream: None });
                    self.event(Event::VideoStop);
                    if current.host_screen {
                        self.event(Event::HostScreen {
                            open: false,
                            by_phone: true,
                            receiver: false,
                        });
                    }
                    if let Some(setup) = &self.iap2_setup {
                        setup.clear_reported();
                    }
                }
            }
            _ => {}
        }
    }

    fn on_video_frame(&mut self, data: Bytes, timestamp: u64) {
        let Some(current) = &mut self.session else {
            return;
        };
        if current.host_screen {
            return;
        }
        let Some(length_size) = current.nal_length_size else {
            debug!("video frame before the configuration");
            return;
        };
        let annexb = match video::access_unit_to_annexb(data, length_size) {
            Ok(annexb) => annexb,
            Err(err) => {
                debug!(%err, "unusable video frame");
                return;
            }
        };
        let delivered = self.sink.send(Output::VideoFrame {
            data: annexb,
            pts_us: video::ntp_to_micros(timestamp),
        });
        if !delivered
            && current
                .last_key_frame_request
                .is_none_or(|at| at.elapsed() >= KEY_FRAME_BACKOFF)
        {
            debug!("video frame dropped; asking for a key frame");
            current.last_key_frame_request = Some(Instant::now());
            current.handle.force_key_frame();
        }
    }

    fn on_modes_changed(&mut self, modes: &plist::Dictionary) {
        let Some(current) = &mut self.session else {
            return;
        };
        if !current.host_screen {
            return;
        }
        match screen_owner(modes) {
            Some(ENTITY_ACCESSORY) => current.host_screen_confirmed = true,
            Some(ENTITY_CONTROLLER) if current.host_screen_confirmed => {
                info!("the phone took the screen back from the host screen");
                current.host_screen = false;
                current.handle.force_key_frame();
                self.metadata.set("hostScreen", Value::Null);
                self.event(Event::HostScreen {
                    open: false,
                    by_phone: true,
                    receiver: false,
                });
            }
            _ => {}
        }
    }

    /// Gives the screen to Android: the phone's host app icon (`receiver` false: Android's
    /// launcher), or Back held on a remote (`receiver` true: the receiver's own screen, also
    /// with the dock icon turned off).
    fn open_host_screen(&mut self, url: Option<&str>, receiver: bool) {
        let label = match &self.info.oem_app {
            Some(app) => app.label.clone(),
            None if receiver => self.info.name.clone(),
            None => return,
        };
        let Some(current) = &mut self.session else {
            return;
        };
        if receiver {
            info!("Back held: showing the receiver's screen");
        } else {
            info!(?url, "host app opened on the phone");
        }
        // Let go of held knob keys on the phone before the screen goes.
        for output in current.knob.release_all() {
            if let KnobOutput::Report(state) = output {
                current
                    .handle
                    .send_hid_report(hid::uuid::KNOB, &hid::knob_report(state));
            }
        }
        // The view's own release of a held finger comes once the host screen is up, when
        // touches no longer reach the phone.
        if let Some(report) = current.fingers.lift() {
            current
                .handle
                .send_hid_report(hid::uuid::TOUCHSCREEN, &report);
        }
        current
            .handle
            .change_modes(carplay_airplay::info::take_screen_modes());
        current.host_screen = true;
        current.host_screen_confirmed = false;
        self.metadata
            .set("hostScreen", json!({ "open": true, "label": label }));
        self.event(Event::HostScreen {
            open: true,
            by_phone: false,
            receiver,
        });
    }

    fn return_to_carplay(&mut self) {
        let Some(current) = &mut self.session else {
            return;
        };
        if !current.host_screen {
            // Already CarPlay; still make sure the picture comes back.
            current.handle.force_key_frame();
            return;
        }
        info!("back to CarPlay from the host screen");
        current.host_screen = false;
        current
            .handle
            .change_modes(carplay_airplay::info::untake_screen_modes());
        current.handle.request_ui(None);
        current.handle.force_key_frame();
        self.metadata.set("hostScreen", Value::Null);
        self.event(Event::HostScreen {
            open: false,
            by_phone: false,
            receiver: false,
        });
    }

    fn on_input(&mut self, input: Input, notices: &mpsc::UnboundedSender<Notice>) {
        match input {
            Input::BluetoothOpened { conn, peer } => self.open_link(conn, &peer, notices),
            Input::BluetoothData { conn, data } => {
                if let Some(link) = self.links.get(&conn) {
                    let _ = link.inbound.send(data);
                }
            }
            Input::BluetoothClosed { conn } => {
                if self.links.remove(&conn).is_some() {
                    info!(conn, "Bluetooth connection closed");
                }
                self.link_gone(conn);
            }
            Input::PhoneFound { addrs } => {
                let recently = self
                    .last_invite
                    .is_some_and(|t| t.elapsed() < Duration::from_secs(10));
                if self.session.is_none() && !recently && !self.held() && !addrs.is_empty() {
                    self.last_invite = Some(Instant::now());
                    tokio::spawn(invite_phone(addrs, self.info.device_id));
                }
            }
            Input::Touch(touch) => {
                if let Some(current) = self.session.as_mut().filter(|c| !c.host_screen) {
                    let screen = (
                        self.info.display.width_pixels,
                        self.info.display.height_pixels,
                    );
                    if let Some(report) = current.fingers.apply(touch, screen) {
                        current
                            .handle
                            .send_hid_report(hid::uuid::TOUCHSCREEN, &report);
                    }
                }
            }
            Input::Key(key) => {
                if let Some(current) = self.session.as_ref().filter(|c| !c.host_screen) {
                    debug!(?key, "key");
                    key.send(&current.handle);
                }
            }
            Input::Knob { key, down } => {
                if let Some(current) = self.session.as_mut().filter(|c| !c.host_screen) {
                    debug!(?key, down, "knob key");
                    let now = Instant::now();
                    let outputs = if down {
                        current.knob.key_down(key, now)
                    } else {
                        current.knob.key_up(key, now)
                    };
                    self.knob_outputs(outputs);
                }
            }
            Input::KnobRelease => {
                if let Some(current) = self.session.as_mut() {
                    let outputs = current.knob.release_all();
                    self.knob_outputs(outputs);
                }
            }
            Input::Microphone { stream, data } => {
                if let Some(current) = &self.session
                    && let Some(format) = current.mics.get(&stream)
                    && let Some((payload, frames)) = format.packet(&data)
                {
                    current
                        .handle
                        .send_microphone(StreamId(stream), Bytes::from(payload), frames);
                }
            }
            Input::ReturnToCarPlay => self.return_to_carplay(),
            Input::RequestKeyFrame => {
                if let Some(current) = &self.session {
                    current.handle.force_key_frame();
                }
            }
            Input::NightMode(night) => {
                self.night_mode = night;
                if let Some(current) = &self.session {
                    current.handle.set_night_mode(night);
                }
            }
            Input::ForgetPhone(address) => self.forget_phone(&address),
            Input::Disconnect => {
                if let Some(current) = &self.session {
                    info!("Disconnect on the home screen: ending the session");
                    self.hold_off = Some(Instant::now() + DISCONNECT_HOLD_OFF);
                    current.handle.close();
                }
            }
            Input::SharedSettings {
                ssid,
                passphrase,
                passphrase_skipped,
            } => self.on_shared_settings(ssid, passphrase, passphrase_skipped),
            Input::Stop => {}
        }
    }

    /// Shared-network mode: the user typed what the phone did not give (or skipped the
    /// password). Links from now on hand over the network without asking the phone, and a
    /// link waiting for a network gets it.
    fn on_shared_settings(&mut self, ssid: String, passphrase: String, passphrase_skipped: bool) {
        let (Some(request), Some(setup)) = (self.shared_request.as_mut(), &self.iap2_setup) else {
            return;
        };
        request.ssid = Some(ssid);
        request.passphrase = Some(passphrase);
        request.passphrase_skipped = passphrase_skipped;
        match SharedNetwork::select(&request.host(), &request.settings()) {
            Ok(network) => {
                info!(
                    ssid = network.ssid,
                    passphrase_from = crate::shared::origin(network.passphrase_origin),
                    "shared network set by the user"
                );
                setup.choose(network.wifi_credentials());
                self.on_shared_network(Ok(network));
            }
            Err(err) => {
                warn!(%err, "the network the user set cannot be used");
                self.on_shared_network(Err(crate::shared::capitalize(&err.to_string())));
            }
        }
    }

    /// Shared-network mode: the network handed to the phone, or why none can be.
    fn on_shared_network(&mut self, chosen: Result<SharedNetwork, String>) {
        match chosen {
            Ok(network) => {
                match &mut self.connection_watch {
                    Some(watch) => watch.set_ssid(network.ssid.clone()),
                    None => {
                        self.connection_watch = Some(ConnectionWatch::new(network.ssid.clone()));
                    }
                }
                // Kept by the app, so the next start does not ask the phone again; the name
                // only when Android does not show it (a network the device moves to later
                // should win over an old answer).
                let host_ssid = self
                    .shared_request
                    .as_ref()
                    .and_then(|r| r.host_ssid.as_deref())
                    .is_some_and(|s| !s.is_empty());
                let remember_ssid = (network.ssid_origin == Origin::Device && !host_ssid)
                    .then(|| network.ssid.clone());
                let remember_passphrase = (network.passphrase_origin == Origin::Device)
                    .then(|| network.passphrase.clone());
                self.event(Event::SharedNetwork {
                    ssid: network.ssid,
                    ssid_from: crate::shared::origin(network.ssid_origin),
                    passphrase_from: crate::shared::origin(network.passphrase_origin),
                    remember_ssid,
                    remember_passphrase,
                });
            }
            Err(message) => {
                self.network_problem = Some(NetworkProblem::NoNetwork);
                self.event(Event::NetworkProblem {
                    message: Some(message),
                    no_connection: false,
                });
            }
        }
    }

    /// A Bluetooth link ended. When it was the last one left with no network to hand its
    /// phone, the app stops showing that problem, as the Linux receiver's finding goes with
    /// its link (`carplay::iap2::no_network_finding`): the next link asks the phone again.
    fn link_gone(&mut self, conn: u64) {
        if self.unshared.ended(conn) && self.network_problem == Some(NetworkProblem::NoNetwork) {
            self.network_problem = None;
            self.event(Event::NetworkProblem {
                message: None,
                no_connection: false,
            });
        }
    }

    /// On a shared network: the iPhone was asked to start CarPlay and has not connected.
    fn on_connection_timeout(&mut self) {
        let Some(watch) = &mut self.connection_watch else {
            return;
        };
        if let Some(message) = watch.handle_timeout(Instant::now()) {
            warn!("{message}");
            self.network_problem = Some(NetworkProblem::NoConnection);
            self.event(Event::NetworkProblem {
                message: Some(crate::shared::capitalize(&message)),
                no_connection: true,
            });
            if self
                .iap2_setup
                .as_ref()
                .is_some_and(|setup| setup.forget_phone_answer())
            {
                info!("forgot the iPhone's network: it did not connect over it");
            }
        }
    }

    /// Centres a tilt, repeats a held key, or turns a held Back into the receiver's screen.
    fn on_knob_timeout(&mut self) {
        if let Some(current) = self.session.as_mut() {
            let outputs = current.knob.handle_timeout(Instant::now());
            self.knob_outputs(outputs);
        }
    }

    fn knob_outputs(&mut self, outputs: Vec<KnobOutput>) {
        for output in outputs {
            match output {
                KnobOutput::Report(state) => {
                    if let Some(current) = self.session.as_ref().filter(|c| !c.host_screen) {
                        current
                            .handle
                            .send_hid_report(hid::uuid::KNOB, &hid::knob_report(state));
                    }
                }
                KnobOutput::HostScreen => self.open_host_screen(None, true),
            }
        }
    }

    /// Whether Disconnect still keeps the receiver from reaching out to phones.
    fn held(&self) -> bool {
        self.hold_off.is_some_and(|t| Instant::now() < t)
    }

    /// Ties the session's phone to its CarPlay pairing once both are known, so forgetting
    /// the phone removes the pairing too.
    fn link_pairing(&self) {
        if let Some(current) = &self.session
            && let (Some(address), Some(id)) = (&current.address, &current.controller)
            && let Err(err) = self.state.link_pairing(address, id)
        {
            warn!("{err:#}");
        }
    }

    /// Forget on the home screen: ends the phone's session if it is the connected one, then
    /// removes its entry and its CarPlay pairing. (The app removes the Bluetooth bond.)
    fn forget_phone(&mut self, address: &str) {
        if let Some(current) = &self.session
            && current
                .address
                .as_deref()
                .is_some_and(|a| a.eq_ignore_ascii_case(address))
        {
            info!(%address, "ending the session of the iPhone being forgotten");
            current.handle.close();
        }
        match self.state.forget_phone(address) {
            Ok(pairing) => info!(%address, carplay_pairing_removed = pairing, "forgot the iPhone"),
            Err(err) => warn!("{err:#}"),
        }
        self.event(Event::Phones);
    }

    fn open_link(&mut self, conn: u64, peer: &str, notices: &mpsc::UnboundedSender<Notice>) {
        let Some(setup) = self.iap2_setup.clone() else {
            warn!(
                conn,
                "no Wi-Fi network to hand the phone; closing the Bluetooth connection"
            );
            self.event(Event::BluetoothClose { conn });
            return;
        };
        info!(conn, peer, "iAP2 connection over Bluetooth");
        // Before it is remembered: the home screen walks only a new phone through pairing.
        let address = peer.to_ascii_uppercase();
        let new_phone = !self
            .state
            .known_phones()
            .iter()
            .any(|p| p.bluetooth_address == address);
        if let Err(err) = self.state.remember_phone(peer, None) {
            warn!("{err:#}");
        }
        self.event(Event::Phones);
        let (inbound, rx) = mpsc::unbounded_channel();
        let sink = self.sink.clone();
        let notices = notices.clone();
        let task = tokio::spawn(async move {
            let note_tx = notices.clone();
            let result = iap2::serve_bluetooth(
                rx,
                move |data| {
                    sink.send(Output::BluetoothWrite { conn, data });
                },
                &setup,
                move |note| {
                    let _ = note_tx.send(Notice::Note(conn, note));
                },
            )
            .await;
            let _ = notices.send(Notice::LinkEnded(conn, result));
        });
        self.links.insert(
            conn,
            Link {
                peer: address,
                inbound,
                task,
                phone: None,
                asked_to_start: false,
                new_phone,
            },
        );
    }

    fn on_notice(&mut self, notice: Notice) {
        match notice {
            Notice::LinkEnded(conn, result) => {
                match result {
                    Ok(Ended::Closed) => {}
                    Ok(Ended::StartIgnored | Ended::BootstrapStalled) => {
                        info!(conn, "dropping Bluetooth so the phone is asked again");
                    }
                    Err(err) => warn!(conn, "iAP2 over Bluetooth ended: {err:#}"),
                }
                if self.links.remove(&conn).is_some() {
                    self.event(Event::BluetoothClose { conn });
                }
                self.link_gone(conn);
            }
            Notice::Note(_, Note::PhoneWifiAsked) => self.event(Event::PhoneWifi {
                outcome: "asked",
                ssid: None,
                problem: None,
            }),
            Notice::Note(
                _,
                Note::PhoneWifi {
                    outcome,
                    ssid,
                    problem,
                },
            ) => self.event(Event::PhoneWifi {
                outcome,
                ssid,
                problem,
            }),
            Notice::Note(conn, Note::SharedNetwork(chosen)) => {
                self.unshared.chose(conn, chosen.is_ok());
                self.on_shared_network(chosen);
            }
            Notice::Note(conn, note) => {
                let mut identified = None;
                if let Some(link) = self.links.get_mut(&conn) {
                    match note {
                        Note::Identified => identified = Some(link.peer.clone()),
                        Note::DeviceName(name) => link.phone = Some(name),
                        Note::StartSessionSent => {
                            link.asked_to_start = true;
                            if let Some(watch) = &mut self.connection_watch {
                                watch.start_session_sent(Instant::now());
                            }
                        }
                        Note::Authenticated
                        | Note::DeviceBluetooth(_)
                        | Note::PhoneWifiAsked
                        | Note::PhoneWifi { .. }
                        | Note::SharedNetwork(_) => {}
                    }
                }
                if let Some(address) = identified {
                    self.let_unpaired_phone_pair(&address);
                    self.event(Event::PhoneIdentified { address });
                }
            }
        }
    }

    /// A phone with no CarPlay pairing identified over Bluetooth: it may pair over Wi-Fi for
    /// [`PAIRING_GRACE`], also when it was paired in Android's Bluetooth settings rather
    /// than in the app's pairing window. Only a phone bonded with this device gets here (the
    /// app's RFCOMM socket is the secure kind).
    fn let_unpaired_phone_pair(&self, address: &str) {
        let paired = self
            .state
            .known_phones()
            .into_iter()
            .find(|p| p.bluetooth_address == address)
            .and_then(|p| p.pairing_id)
            .is_some_and(|id| self.state.has_pairing(&id));
        if !paired {
            info!(%address, "an iPhone with no CarPlay pairing identified over Bluetooth");
            self.pairing.open_for(PAIRING_GRACE);
        }
    }

    /// Asks the app to dial the most recently seen iPhones: a phone that paired before
    /// reconnects only if called.
    fn dial_known_phones(&self) {
        if self.session.is_some()
            || !self.links.is_empty()
            || self.iap2_setup.is_none()
            || self.held()
        {
            return;
        }
        let addresses = self
            .state
            .known_phones()
            .into_iter()
            .map(|p| p.bluetooth_address)
            .collect();
        self.event(Event::DialPhones { addresses });
    }
}

async fn invite_phone(targets: Vec<SocketAddr>, device_id: MacAddress) {
    for attempt in 1..=INVITE_ATTEMPTS {
        for target in &targets {
            match invite::send_invite(*target, device_id, carplay_airplay::info::SOURCE_VERSION)
                .await
            {
                Ok(status) => {
                    info!(%target, status, "invited the iPhone to connect");
                    if (200..300).contains(&status) {
                        return;
                    }
                }
                Err(err) => debug!(%target, attempt, %err, "invite failed"),
            }
        }
        tokio::time::sleep(INVITE_GAP).await;
    }
    warn!("the iPhone did not accept the invite");
}

/// The session an event is about.
fn session_of(event: &SessionEvent) -> SessionId {
    match event {
        SessionEvent::Started { session, .. }
        | SessionEvent::Verified { session, .. }
        | SessionEvent::Phone { session, .. }
        | SessionEvent::VideoConfig { session, .. }
        | SessionEvent::VideoFrame { session, .. }
        | SessionEvent::VideoStopped { session }
        | SessionEvent::AudioStarted { session, .. }
        | SessionEvent::Audio { session, .. }
        | SessionEvent::AudioStopped { session, .. }
        | SessionEvent::ModesChanged { session, .. }
        | SessionEvent::DisableBluetooth { session, .. }
        | SessionEvent::DuckAudio { session, .. }
        | SessionEvent::UnduckAudio { session, .. }
        | SessionEvent::RequestUi { session, .. }
        | SessionEvent::PhoneCommand { session, .. }
        | SessionEvent::Iap2TunnelOpened { session }
        | SessionEvent::Iap2TunnelClosed { session }
        | SessionEvent::Iap2Data { session, .. }
        | SessionEvent::Ended { session, .. } => *session,
    }
}

/// Who owns the main screen (resource 1) in a `modesChanged` report.
fn screen_owner(modes: &plist::Dictionary) -> Option<i64> {
    modes
        .get("resources")?
        .as_array()?
        .iter()
        .filter_map(plist::Value::as_dictionary)
        .find(|r| {
            r.get("resourceID")
                .and_then(plist::Value::as_signed_integer)
                == Some(1)
        })?
        .get("entity")?
        .as_signed_integer()
}

fn ramp_ms(duration_ms: f64) -> u32 {
    let ms = duration_ms.clamp(0.0, 10_000.0);
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    let ms = ms.round() as u32;
    ms
}

#[allow(clippy::cast_possible_truncation)]
fn clamp_db(db: f64) -> f32 {
    db.clamp(-96.0, 0.0) as f32
}

/// Passes what a session reports, besides video and audio data, to the metadata document
/// (as the Linux receiver does).
fn record_metadata(metadata: &Metadata, event: &SessionEvent) {
    match event {
        SessionEvent::Started { session, peer, .. } => {
            metadata.set(
                "session",
                json!({ "id": session.0, "peer": peer.to_string() }),
            );
            metadata.set("hostScreen", Value::Null);
            metadata.log("session", "started", json!(peer.to_string()));
        }
        SessionEvent::Phone { info, .. } => metadata.set(
            "phone",
            json!({
                "name": info.name,
                "model": info.model,
                "osVersion": info.os_version,
                "sourceVersion": info.source_version,
                "bluetoothAddress": info.device_id,
            }),
        ),
        SessionEvent::VideoConfig { codec, .. } => {
            metadata.set("video", json!({ "codec": format!("{codec:?}") }));
        }
        SessionEvent::VideoStopped { .. } => metadata.set("video", Value::Null),
        SessionEvent::AudioStarted { stream, .. } => {
            let mut update = Map::new();
            update.insert(
                stream.id.0.to_string(),
                json!({
                    "type": stream.stream_type,
                    "audioType": stream.audio_type,
                    "format": format!("{:?}", stream.format),
                    "microphone": stream.wants_microphone,
                }),
            );
            metadata.merge("audio", Value::Object(update));
        }
        SessionEvent::AudioStopped { stream, .. } => {
            let mut update = Map::new();
            update.insert(stream.0.to_string(), Value::Null);
            metadata.merge("audio", Value::Object(update));
        }
        SessionEvent::DuckAudio {
            duration_ms,
            volume_db,
            ..
        } => metadata.set(
            "ducking",
            json!({ "volumeDb": volume_db, "durationMs": duration_ms }),
        ),
        SessionEvent::UnduckAudio { .. } => metadata.set("ducking", Value::Null),
        SessionEvent::ModesChanged { modes, .. } => {
            let modes = metadata::dictionary_to_json(modes);
            metadata.log("session", "modesChanged", modes.clone());
            metadata.set("modes", modes);
        }
        SessionEvent::DisableBluetooth { device_id, .. } => {
            metadata.log("session", "disableBluetooth", json!(device_id));
        }
        SessionEvent::RequestUi { url, .. } => {
            metadata.log("session", "requestUI", json!({ "url": url }));
        }
        SessionEvent::PhoneCommand { kind, params, .. } => {
            metadata.log("session", kind, metadata::dictionary_to_json(params));
        }
        SessionEvent::Iap2TunnelOpened { .. } => {
            metadata.log("session", "iap2TunnelOpened", Value::Null);
        }
        SessionEvent::Iap2TunnelClosed { .. } => {
            metadata.log("session", "iap2TunnelClosed", Value::Null);
        }
        // What the phone reported over iAP2 (Now Playing, navigation, calls) is cleared with
        // `Iap2Setup::clear_reported` when the session ends.
        SessionEvent::Ended { reason, .. } => {
            metadata.clear(&[
                "session",
                "phone",
                "video",
                "audio",
                "ducking",
                "modes",
                "hostScreen",
            ]);
            metadata.log("session", "ended", json!(reason));
        }
        _ => {}
    }
}

#[cfg(test)]
mod tests {
    use std::net::Ipv4Addr;
    use std::sync::mpsc as std_mpsc;

    use carplay_airplay::rtsp::Request;
    use carplay_hap::{ControllerPairing, PairingStore};
    use carplay_sim::{ControlClient, EventClient, PhoneIdentity, TimingResponder};

    use super::*;

    const LOCALHOST: IpAddr = IpAddr::V4(Ipv4Addr::LOCALHOST);
    /// Bit 23: AAC-LC 48 kHz stereo.
    const AAC_LC: u64 = 1 << 23;

    /// A receiver on a free loopback port; what it asks of the app arrives on the channel.
    fn receiver(name: &str) -> (Receiver, std_mpsc::Receiver<Output>, std::path::PathBuf) {
        let dir = crate::state::tests::temp_dir(name);
        let config = Config::from_json(
            r#"{"name": "Test Car", "port": 0,
                "display": {"widthPixels": 800, "heightPixels": 480, "xdpi": 160, "ydpi": 160}}"#,
        )
        .unwrap();
        let (tx, outputs) = std_mpsc::channel();
        let sink: Arc<dyn Sink> = Arc::new(move |output: Output| {
            let _ = tx.send(output);
            true
        });
        let coprocessor = Arc::new(carplay_mfi::testing::coprocessor());
        let receiver = Receiver::start_with(&config, &dir, sink, coprocessor).unwrap();
        // The tests' phones pair for the first time.
        receiver.set_pairing_open(true);
        (receiver, outputs, dir)
    }

    /// The receiver's main loop with no session and nothing running, outside a receiver:
    /// what it asks of the app arrives on the channel.
    fn idle_main(name: &str) -> (Main, std_mpsc::Receiver<Output>, std::path::PathBuf) {
        let dir = crate::state::tests::temp_dir(name);
        let config = Config::from_json(
            r#"{"name": "Test Car", "port": 0,
                "display": {"widthPixels": 800, "heightPixels": 480, "xdpi": 160, "ydpi": 160}}"#,
        )
        .unwrap();
        let (tx, outputs) = std_mpsc::channel();
        let sink: Arc<dyn Sink> = Arc::new(move |output: Output| {
            let _ = tx.send(output);
            true
        });
        let state = Arc::new(State::open(&dir).unwrap());
        let info = config
            .receiver_info(
                &state.accessory_identity(),
                MacAddress([2, 0, 0, 0, 0, 1]),
                MacAddress([2, 0, 0, 0, 0, 2]),
            )
            .unwrap();
        let main = Main {
            server: None,
            sink,
            state,
            metadata: Metadata::new(),
            night_mode: false,
            info,
            microphone: false,
            knob_layout: config.knob_layout.into(),
            connection_watch: None,
            network_problem: None,
            unshared: Unshared::default(),
            shared_request: None,
            iap2_setup: None,
            sessions_started: watch::channel(0).0,
            session: None,
            others: HashMap::new(),
            tunnel: None,
            links: HashMap::new(),
            last_invite: None,
            last_status: None,
            hold_off: None,
            pairing: PairingWindow::default(),
        };
        (main, outputs, dir)
    }

    /// Only the current session, which holds the server's session, has the phone it names
    /// dropped from Bluetooth; any session's `disableBluetooth` did that.
    #[test]
    fn a_disable_bluetooth_from_another_session_is_ignored() {
        let (mut main, outputs, dir) = idle_main("disable-bluetooth");
        main.on_session_event(SessionEvent::DisableBluetooth {
            session: SessionId(7),
            device_id: "4C:90:BB:44:B8:73".into(),
        });
        let told: Vec<Output> = outputs.try_iter().collect();
        assert!(
            !told
                .iter()
                .any(|o| matches!(o, Output::Event(Event::DisableBluetooth { .. }))),
            "{told:?}"
        );
        drop(main);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// A phone with no CarPlay pairing that identifies over Bluetooth may pair over Wi-Fi
    /// for a while, also when the app opened no pairing window (the phone was paired in
    /// Android's Bluetooth settings); one that has a pairing opens nothing.
    #[test]
    fn a_phone_with_no_pairing_identified_over_bluetooth_may_pair() {
        let (mut main, _outputs, dir) = idle_main("identified-pairs");
        let runtime = tokio::runtime::Runtime::new().unwrap();
        let _guard = runtime.enter();
        let identify = |main: &mut Main, conn, address: &str| {
            main.state.remember_phone(address, None).unwrap();
            let (inbound, _) = mpsc::unbounded_channel();
            let link = Link {
                peer: address.to_owned(),
                inbound,
                task: tokio::spawn(async {}),
                phone: None,
                asked_to_start: false,
                new_phone: false,
            };
            main.links.insert(conn, link);
            main.on_notice(Notice::Note(conn, Note::Identified));
        };

        let paired = "AA:BB:CC:DD:EE:01";
        main.state
            .put(ControllerPairing {
                id: b"paired".to_vec(),
                public_key: [1; 32],
                admin: true,
            })
            .unwrap();
        main.state.remember_phone(paired, None).unwrap();
        main.state.link_pairing(paired, "paired").unwrap();
        identify(&mut main, 1, paired);
        assert!(!main.pairing.is_open(), "a phone with a pairing");

        identify(&mut main, 2, "AA:BB:CC:DD:EE:02");
        assert!(main.pairing.is_open(), "a phone with none");
        drop(main);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// The outputs up to the first one that matches `wanted`, waiting up to 10 s for it.
    fn until(
        outputs: &std_mpsc::Receiver<Output>,
        wanted: impl Fn(&Output) -> bool,
    ) -> Vec<Output> {
        let deadline = Instant::now() + Duration::from_secs(10);
        let mut seen = Vec::new();
        loop {
            let left = deadline.saturating_duration_since(Instant::now());
            let Ok(output) = outputs.recv_timeout(left) else {
                panic!("not among the outputs: {seen:?}");
            };
            let done = wanted(&output);
            seen.push(output);
            if done {
                return seen;
            }
        }
    }

    fn connected_to(output: &Output, name: &str) -> bool {
        matches!(
            output,
            Output::Event(Event::Status { phase: "connected", phone: Some(phone), .. }) if phone == name
        )
    }

    fn audio_open(output: &Output, stream: u64) -> bool {
        matches!(output, Output::AudioOpen(open) if open.stream == stream)
    }

    /// The app is told to stop the session's picture or sound, or that the status changed.
    fn stops(output: &Output) -> bool {
        matches!(
            output,
            Output::Event(Event::VideoStop | Event::AudioClose { .. } | Event::Status { .. })
        )
    }

    fn metadata(output: &Output) -> Option<Value> {
        match output {
            Output::Event(Event::Metadata { json }) => serde_json::from_str(json).ok(),
            _ => None,
        }
    }

    /// A connection that opens while a phone runs CarPlay (a device probing the network,
    /// another phone) leaves the screen, the sound and the metadata to that phone; the
    /// server refuses the other phone's SETUP until the first is gone, and then the other
    /// phone takes the screen with the pairing it verified with.
    #[test]
    fn a_connection_that_opens_during_a_session_leaves_it_alone() {
        const NAME: &str = "Simulated iPhone";
        let (receiver, outputs, dir) = receiver("stray");
        let control = SocketAddr::new(LOCALHOST, receiver.port());
        let runtime = tokio::runtime::Runtime::new().unwrap();
        let other = PhoneIdentity::generate();
        runtime.block_on(async {
            let timing = TimingResponder::spawn(LOCALHOST).await.unwrap();

            // A phone sets up CarPlay.
            let phone = PhoneIdentity::generate();
            let mut first = ControlClient::connect(control).await.unwrap();
            let accessory = first.pair_setup(&phone).await.unwrap();
            first
                .pair_verify(&phone, accessory.public_key)
                .await
                .unwrap();
            first
                .setup_session(&phone, timing.port(), &[])
                .await
                .unwrap();
            until(&outputs, |o| connected_to(o, NAME));

            // A connection that only asks for /info, refused before pairing.
            let mut stray = ControlClient::connect(control).await.unwrap();
            let refused = stray
                .request(Request::new("GET", "/info", "RTSP/1.0"))
                .await
                .unwrap();
            assert_eq!(refused.status, 403);
            first.setup_audio(102, "media", 1, AAC_LC).await.unwrap();
            let seen = until(&outputs, |o| audio_open(o, 1));
            assert!(!seen.iter().any(stops), "{seen:?}");

            // It goes away: the session's metadata stays.
            drop(stray);
            tokio::time::sleep(Duration::from_millis(300)).await;
            first.setup_audio(101, "alert", 2, AAC_LC).await.unwrap();
            let seen = until(&outputs, |o| {
                metadata(o).is_some_and(|doc| doc["audio"].get("2").is_some())
            });
            assert!(!seen.iter().any(stops), "{seen:?}");
            let doc = seen.last().and_then(metadata).unwrap();
            assert_eq!(
                doc["phone"]["bluetoothAddress"],
                phone.bluetooth_id.as_str()
            );
            let peer = first.local_addr().unwrap().to_string();
            assert_eq!(doc["session"]["peer"], peer.as_str());

            // Another phone pairs; its SETUP is refused while the first runs.
            let mut second = ControlClient::connect(control).await.unwrap();
            let accessory = second.pair_setup(&other).await.unwrap();
            second
                .pair_verify(&other, accessory.public_key)
                .await
                .unwrap();
            assert!(
                second
                    .setup_session(&other, timing.port(), &[])
                    .await
                    .is_err()
            );
            first.setup_audio(100, "default", 3, AAC_LC).await.unwrap();
            let seen = until(&outputs, |o| audio_open(o, 3));
            assert!(!seen.iter().any(stops), "{seen:?}");

            // Once the first phone is gone, the second sets up CarPlay and takes the screen.
            drop(first);
            until(&outputs, |o| {
                matches!(
                    o,
                    Output::Event(Event::Status {
                        phase: "waiting",
                        ..
                    })
                )
            });
            second
                .setup_session(&other, timing.port(), &[])
                .await
                .unwrap();
            until(&outputs, |o| connected_to(o, NAME));
            second.setup_audio(102, "media", 4, AAC_LC).await.unwrap();
            until(&outputs, |o| audio_open(o, 4));
            let peer = second.local_addr().unwrap().to_string();
            until(&outputs, |o| {
                metadata(o).is_some_and(|doc| doc["session"]["peer"] == peer.as_str())
            });
        });
        receiver.stop();
        // Its pairing is tied to it, so forgetting it removes the pairing.
        let state = State::open(&dir).unwrap();
        let known = state
            .known_phones()
            .into_iter()
            .find(|p| p.bluetooth_address == other.bluetooth_id)
            .unwrap();
        assert_eq!(known.pairing_id.as_deref(), Some(other.id.as_str()));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// Android's dark theme switched while no phone was connected: the next session is told
    /// so once it runs, though `/info` still gives the appearance the receiver started with.
    #[test]
    fn a_session_gets_the_appearance_set_before_it() {
        let (receiver, _outputs, dir) = receiver("night");
        receiver.send(Input::NightMode(true));
        let control = SocketAddr::new(LOCALHOST, receiver.port());
        let runtime = tokio::runtime::Runtime::new().unwrap();
        runtime.block_on(async {
            let timing = TimingResponder::spawn(LOCALHOST).await.unwrap();
            let phone = PhoneIdentity::generate();
            let mut client = ControlClient::connect(control).await.unwrap();
            let accessory = client.pair_setup(&phone).await.unwrap();
            client
                .pair_verify(&phone, accessory.public_key)
                .await
                .unwrap();
            let shared = *client.shared_secret().unwrap();
            let info = client.info().await.unwrap();
            assert_eq!(info.get("nightMode"), Some(&plist::Value::Boolean(false)));
            let ports = client
                .setup_session(&phone, timing.port(), &[])
                .await
                .unwrap();
            let mut events = EventClient::connect(SocketAddr::new(LOCALHOST, ports.event), &shared)
                .await
                .unwrap();
            client.record().await.unwrap();
            let params = loop {
                let command = tokio::time::timeout(Duration::from_secs(5), events.next_command())
                    .await
                    .expect("setNightMode")
                    .unwrap();
                if command.get("type").and_then(plist::Value::as_string) == Some("setNightMode") {
                    break command.get("params").cloned();
                }
            };
            let night = params
                .as_ref()
                .and_then(plist::Value::as_dictionary)
                .and_then(|p| p.get("nightMode"));
            assert_eq!(night, Some(&plist::Value::Boolean(true)));
        });
        receiver.stop();
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// A finger held on CarPlay when the host screen opens (here: Back held on a remote) is
    /// lifted on the phone first: the view's release comes after, when touches no longer
    /// reach the phone.
    #[test]
    fn a_finger_held_when_the_host_screen_opens_is_lifted() {
        let (receiver, _outputs, dir) = receiver("lift");
        let control = SocketAddr::new(LOCALHOST, receiver.port());
        let runtime = tokio::runtime::Runtime::new().unwrap();
        runtime.block_on(async {
            let timing = TimingResponder::spawn(LOCALHOST).await.unwrap();
            let phone = PhoneIdentity::generate();
            let mut client = ControlClient::connect(control).await.unwrap();
            let accessory = client.pair_setup(&phone).await.unwrap();
            client
                .pair_verify(&phone, accessory.public_key)
                .await
                .unwrap();
            let shared = *client.shared_secret().unwrap();
            let ports = client
                .setup_session(&phone, timing.port(), &[])
                .await
                .unwrap();
            let mut events = EventClient::connect(SocketAddr::new(LOCALHOST, ports.event), &shared)
                .await
                .unwrap();
            client.record().await.unwrap();
            // The next command other than the appearance: its type, and its touchscreen
            // report if it is one.
            let mut next = async || -> (String, Option<Vec<u8>>) {
                loop {
                    let command =
                        tokio::time::timeout(Duration::from_secs(5), events.next_command())
                            .await
                            .expect("a command")
                            .unwrap();
                    let kind = command.get("type").and_then(plist::Value::as_string);
                    let kind = kind.unwrap_or_default().to_owned();
                    if kind == "setNightMode" {
                        continue;
                    }
                    let touch = (command.get("uuid").and_then(plist::Value::as_string)
                        == Some(hid::uuid::TOUCHSCREEN))
                    .then(|| command.get("hidReport").and_then(plist::Value::as_data));
                    return (kind, touch.flatten().map(<[u8]>::to_vec));
                }
            };
            let touch = |down| {
                Input::Touch(TouchInput {
                    finger: 0,
                    down,
                    x: 100.0,
                    y: 200.0,
                    view_width: 800,
                    view_height: 480,
                })
            };

            receiver.send(touch(true));
            let (kind, report) = next().await;
            assert_eq!(kind, "hidSendReport");
            assert_eq!(&report.unwrap()[..6], &[0, 1, 100, 0, 200, 0]);

            receiver.send(Input::Knob {
                key: KnobKey::Back,
                down: true,
            });
            let (kind, report) = next().await;
            assert_eq!(kind, "hidSendReport", "the finger is lifted first");
            assert_eq!(&report.unwrap()[..6], &[0, 0, 100, 0, 200, 0]);
            assert_eq!(next().await.0, "changeModes");
            // The view's own release, behind the host screen, sends nothing more; back on
            // CarPlay, the next touch is a new one.
            receiver.send(touch(false));
            receiver.send(Input::ReturnToCarPlay);
            assert_eq!(next().await.0, "changeModes");
            receiver.send(touch(true));
            loop {
                let (kind, report) = next().await;
                if let Some(report) = report {
                    assert_eq!(&report[..6], &[0, 1, 100, 0, 200, 0]);
                    break;
                }
                assert_ne!(kind, "hidSendReport", "only the new touch");
            }
        });
        receiver.stop();
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// The status of a phone on Bluetooth says whether it has just paired (it was not a
    /// known phone when its connection opened) or is a known one reconnecting, so the home
    /// screen walks only a new phone through pairing.
    #[test]
    fn the_status_tells_a_phone_that_just_paired_from_one_reconnecting() {
        let dir = crate::state::tests::temp_dir("new-phone");
        let config = Config::from_json(
            r#"{"name": "Test Car", "port": 0,
                "display": {"widthPixels": 800, "heightPixels": 480, "xdpi": 160, "ydpi": 160},
                "network": {"ssid": "DIRECT-ab-Car", "passphrase": "12345678", "channel": 149,
                            "addresses": ["127.0.0.1"]}}"#,
        )
        .unwrap();
        let (tx, outputs) = std_mpsc::channel();
        let sink: Arc<dyn Sink> = Arc::new(move |output: Output| {
            let _ = tx.send(output);
            true
        });
        let coprocessor = Arc::new(carplay_mfi::testing::coprocessor());
        let receiver = Receiver::start_with(&config, &dir, sink, coprocessor).unwrap();
        let on_bluetooth = |output: &Output| match output {
            Output::Event(Event::Status {
                phase: "bluetooth",
                new_phone,
                ..
            }) => Some(*new_phone),
            _ => None,
        };
        let peer = "aa:bb:cc:dd:ee:01".to_owned();
        receiver.send(Input::BluetoothOpened {
            conn: 1,
            peer: peer.clone(),
        });
        let seen = until(&outputs, |o| on_bluetooth(o).is_some());
        assert_eq!(seen.last().and_then(on_bluetooth), Some(true), "{seen:?}");
        receiver.send(Input::BluetoothClosed { conn: 1 });
        until(&outputs, |o| {
            matches!(
                o,
                Output::Event(Event::Status {
                    phase: "waiting",
                    ..
                })
            )
        });
        // The same phone again: known now.
        receiver.send(Input::BluetoothOpened { conn: 2, peer });
        let seen = until(&outputs, |o| on_bluetooth(o).is_some());
        assert_eq!(seen.last().and_then(on_bluetooth), Some(false), "{seen:?}");
        receiver.stop();
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// The problem of a link left with no network to hand its phone goes when the last such
    /// link ends, as the Linux receiver's finding does, and not while another is open; once
    /// a network can be handed over, no link is left without one.
    #[test]
    fn a_link_without_a_network_takes_its_problem_with_it() {
        let mut unshared = Unshared::default();
        unshared.chose(1, false);
        unshared.chose(2, false);
        assert!(!unshared.ended(1), "link 2 is still without a network");
        assert!(!unshared.ended(7), "a link that had a network");
        assert!(unshared.ended(2));
        assert!(!unshared.ended(2), "once");
        unshared.chose(3, false);
        unshared.chose(4, true);
        assert!(!unshared.ended(3), "a network came for every link");
    }

    /// A receiver that starts tells the app there is no artwork, so a start again (settings
    /// saved during a session) does not leave the last session's cover in the notification.
    #[test]
    fn a_start_clears_the_artwork_the_app_shows() {
        let (receiver, outputs, dir) = receiver("artwork");
        until(&outputs, |o| matches!(o, Output::Artwork(None)));
        receiver.stop();
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// What the app's audio output plays, as its playout reports it, reaches the phone in
    /// the reply to `POST /feedback`.
    #[test]
    fn the_phone_is_told_what_the_app_plays() {
        let (receiver, outputs, dir) = receiver("feedback");
        let control = SocketAddr::new(LOCALHOST, receiver.port());
        let playouts = crate::playout::Playouts::default();
        playouts.set_clock(Some(receiver.playback_clock()));
        let runtime = tokio::runtime::Runtime::new().unwrap();
        runtime.block_on(async {
            let timing = TimingResponder::spawn(LOCALHOST).await.unwrap();
            let phone = PhoneIdentity::generate();
            let mut client = ControlClient::connect(control).await.unwrap();
            let accessory = client.pair_setup(&phone).await.unwrap();
            client
                .pair_verify(&phone, accessory.public_key)
                .await
                .unwrap();
            client
                .setup_session(&phone, timing.port(), &[])
                .await
                .unwrap();
            client.setup_audio(102, "media", 5, AAC_LC).await.unwrap();
            let Some(Output::AudioOpen(open)) = until(&outputs, |o| audio_open(o, 5)).pop() else {
                unreachable!()
            };

            // As the app plays it: 20 ms packets in real time, into a track that holds the
            // cushion before each one.
            let ms = |value: u32| Duration::from_millis(u64::from(value));
            let range =
                carplay_media::PlayoutRange::new(ms(open.cushion_min_ms), ms(open.cushion_max_ms));
            let handle = playouts.open(open.stream, &open.audio_type, range, open.clock_rate);
            playouts.device(handle, ms(20));
            let pcm = vec![0x40u8; 3840];
            let start = Instant::now();
            let mut next = 0u32;
            let streams = tokio::time::timeout(Duration::from_secs(5), async {
                loop {
                    while start + ms(20) * next <= Instant::now() {
                        let queued = if next == 0 { Duration::ZERO } else { range.min };
                        let at = start + ms(20) * next;
                        playouts.packet(handle, at, 960 * next, queued, &pcm, 2, 48_000);
                        next += 1;
                    }
                    let streams = client.feedback_streams().await.unwrap();
                    if !streams.is_empty() {
                        return streams;
                    }
                    tokio::time::sleep(Duration::from_millis(50)).await;
                }
            })
            .await
            .expect("a /feedback reply with the stream");
            assert_eq!(streams.len(), 1, "{streams:?}");
            let stream = &streams[0];
            assert_eq!(stream.get("type"), Some(&plist::Value::Integer(102.into())));
            assert_eq!(stream.get("sr"), Some(&plist::Value::Real(48_000.0)));
            assert_eq!(
                stream.get("streamConnectionID"),
                Some(&plist::Value::Integer(5.into()))
            );

            // A closed stream is not reported.
            playouts.close(handle);
            assert_eq!(
                client.feedback_streams().await.unwrap(),
                Vec::<plist::Dictionary>::new()
            );
        });
        receiver.stop();
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
