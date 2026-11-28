//! The control connection: pairing, MFi-SAP, encryption, SETUP/RECORD/TEARDOWN and the
//! phone's commands. One task per connection; it owns every resource of its session.

use std::collections::HashMap;
use std::net::SocketAddr;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use bytes::{Bytes, BytesMut};
use carplay_hap::channel::{Decryptor, Encryptor};
use carplay_hap::{
    AIRPLAY_SETUP_CODE, PairSetupServer, PairVerifyServer, PairingResponse, SetupOutcome, keys,
    mfi_sap,
};
use plist::{Dictionary, Value};
use rand_core::OsRng;
use socket2::{SockRef, TcpKeepalive};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;
use tokio::net::tcp::OwnedWriteHalf;
use tokio::sync::mpsc;
use tokio::task::{AbortHandle, JoinSet};
use tracing::{debug, info, warn};
use zeroize::Zeroizing;

use super::admission::{Admission, Line, MAX_SESSIONLESS};
use super::events::{self, EventCommand};
use super::liveness::Liveness;
use super::streams::{self, MicSender};
use super::{
    AudioStreamInfo, PhoneInfo, SessionCommand, SessionEvent, SessionHandle, SessionId, StreamId,
};
use crate::info::stream_type;
use crate::playback;
use crate::plist_ext::{
    dictionary_to_binary, get_bool, get_f64, get_i64, get_port, get_string, get_u64_bits, int,
    parse_dictionary,
};
use crate::rtsp::{
    self, CONTENT_TYPE_OCTETS, CONTENT_TYPE_PARAMETERS, CONTENT_TYPE_PLIST, CONTENT_TYPE_TLV8,
    Request, Response,
};
use crate::server::Context;
use crate::timing::ClockSync;
use crate::{audio_format, net};

/// Controller features this receiver enables when the phone offers them. `h.264Level5.1`
/// allows video above 1920 x 1080; the decoder handles any level. With `iAPChannel` the phone
/// opens the iAP2 tunnel (data stream 130), which carries now playing and call state once
/// Bluetooth is dropped; without it, iOS 27 sends none of that during the session.
const SUPPORTED_CONTROLLER_FEATURES: &[&str] = &["viewAreas", "h.264Level5.1", IAP_CHANNEL];
/// The controller feature for iAP2 over `iAPSendMessage` commands.
const IAP_CHANNEL: &str = "iAPChannel";
/// `clientTypeUUID` of the type-130 data stream that carries iAP2.
const IAP2_TUNNEL_CLIENT_TYPE: &str = "E9459FD0-BCAD-4C45-820F-1E72447EF2F2";

/// Logs a line about a request anyone may send without end (see [`Line::Request`]) at
/// `$level`, or at debug past what [`ConnectionLog`](super::admission::ConnectionLog) lets
/// through, so a peer repeating it cannot flood the log.
macro_rules! request_line {
    ($control:expr, $level:ident, $($line:tt)+) => {
        if $control.ctx.sessionless.log.loud(Line::Request) {
            $level!($($line)+);
        } else {
            debug!($($line)+);
        }
    };
}

/// Paths allowed before pair-verify completes.
const UNAUTHENTICATED_PATHS: &[&str] = &["/pair-setup", "/pair-verify", "/auth-setup"];

/// Runs one control connection to completion. `admission` counts it among the connections
/// without a session ([`Context::sessionless`]) from when it was accepted.
pub(crate) async fn run_control_connection(
    stream: TcpStream,
    id: SessionId,
    ctx: Arc<Context>,
    admission: Admission,
    silence_limit: Duration,
    setup_deadline: Duration,
) {
    let peer = stream
        .peer_addr()
        .map_or_else(|_| SocketAddr::from(([0, 0, 0, 0], 0)), net::canonical);
    let local = stream
        .local_addr()
        .unwrap_or_else(|_| SocketAddr::from(([0, 0, 0, 0], 0)));
    let _ = stream.set_nodelay(true);
    if let Err(error) = keep_alive(&stream) {
        debug!(session = id.0, %error, "TCP keepalive not set on the control connection");
    }
    let (commands_tx, commands_rx) = mpsc::unbounded_channel();
    ctx.emit(SessionEvent::Started {
        session: id,
        handle: SessionHandle::new(id, commands_tx.clone()),
        peer,
    });
    // In a flood, past a few lines at info, at debug and summed up (`ConnectionLog`).
    if ctx.sessionless.log.loud(Line::Opened) {
        info!(session = id.0, %peer, "control connection opened");
    } else {
        debug!(session = id.0, %peer, "control connection opened");
    }
    let mut control = Control::new(
        id,
        ctx.clone(),
        peer,
        local,
        commands_tx,
        admission,
        silence_limit,
        setup_deadline,
    );
    let reason = control.run(stream, commands_rx).await;
    control.end_session();
    control.admission = None;
    // A dropped connection was logged where it was dropped.
    if !control.dropped && ctx.sessionless.log.loud(Line::Closed) {
        info!(session = id.0, %reason, "control connection closed");
    } else {
        debug!(session = id.0, %reason, "control connection closed");
    }
    control.ended = true;
    ctx.emit(SessionEvent::Ended {
        session: id,
        reason,
    });
}

/// Something to do after the response has been written.
enum After {
    Nothing,
    /// Switch the control channel to encryption with this shared secret. `controller` is the
    /// pairing identifier of the phone, for a stored (not transient) pairing.
    Encrypt {
        shared: Zeroizing<Vec<u8>>,
        controller: Option<Vec<u8>>,
    },
    /// The screen stream was set up: ask for the UI and a key frame.
    ScreenReady,
    /// RECORD was answered: the session runs, and the commands held back until now go out.
    Recorded,
    /// Close the connection, for this reason.
    Close(String),
}

struct StreamEntry {
    stream_type: i64,
    task: AbortHandle,
    mic: Option<MicSender>,
    /// The iAP2 tunnel (data stream 130).
    iap2_tunnel: bool,
    /// An RTP audio stream's `streamConnectionID` as the phone gave it, and its sample
    /// rate, for `/feedback` replies.
    audio: Option<(Value, u32)>,
}

struct SessionResources {
    event_commands: mpsc::UnboundedSender<EventCommand>,
    tasks: JoinSet<()>,
    clock: Arc<Mutex<ClockSync>>,
}

#[allow(clippy::struct_excessive_bools)] // Independent facts about the connection.
struct Control {
    id: SessionId,
    ctx: Arc<Context>,
    peer: SocketAddr,
    local: SocketAddr,
    pair_setup: Option<PairSetupServer>,
    pair_verify: Option<PairVerifyServer>,
    shared: Option<Zeroizing<Vec<u8>>>,
    encryptor: Option<Encryptor>,
    decryptor: Option<Decryptor>,
    session: Option<SessionResources>,
    streams: HashMap<StreamId, StreamEntry>,
    stream_tasks: JoinSet<()>,
    recorded: bool,
    pending_event_commands: Vec<EventCommand>,
    /// A screen SETUP's requestUI and forceKeyFrame are among the pending commands.
    screen_ready_pending: bool,
    owns_active_slot: bool,
    /// When the phone last sent anything, on the control connection or a stream.
    liveness: Liveness,
    /// A session that has started (RECORD) ends after this long with nothing from the phone.
    silence_limit: Duration,
    /// This session's own commands, for stream tasks that need the control connection
    /// (the screen asking for a key frame).
    commands: mpsc::UnboundedSender<SessionCommand>,
    /// The last `streamID` this receiver chose, for streams the phone gives no
    /// `streamConnectionID` (data streams on iOS 27). Small: senders keep only 32 bits.
    last_stream_id: u32,
    /// A `/feedback` reply has reported playback (logged once).
    told_playback: bool,
    /// The pairing identifier `shared` was verified with, when it comes from pair-verify
    /// against a stored pairing; `None` before pairing and after a transient pair-setup,
    /// which anyone may run with the fixed setup code. Only a stored pairing gives a session
    /// (see [`Control::setup`]).
    verified_controller: Option<Vec<u8>>,
    /// Its place among the connections without a session, while it holds none.
    admission: Option<Admission>,
    /// How long after it was accepted the connection may go without setting up a session.
    setup_limit: Duration,
    /// When that is, until it sets up a session.
    setup_deadline: Option<Instant>,
    /// Closed to make room for another connection without a session.
    dropped: bool,
    /// A session was set up with `shared`: another may not be (see [`Control::setup`]).
    shared_spent: bool,
    /// For each microphone stream this receiver sent on with `shared`, the nonce counter its
    /// next packet would have taken: set up again under the same `streamConnectionID`, it
    /// has the same key, so its nonces carry on from there instead of starting over at zero.
    /// At most [`MAX_MIC_COUNTERS`]: past them, a stream's counter goes into `mic_floor`.
    mic_counters: HashMap<StreamId, u64>,
    /// Where every microphone stream's nonces start at least: past those of each stream
    /// `mic_counters` had no room for. A phone chooses its `streamConnectionID`s, so it could
    /// grow the map for as long as the connection lasts.
    mic_floor: u64,
    /// [`SessionEvent::Ended`] went out (see [`Control::drop`]).
    ended: bool,
}

impl Drop for Control {
    /// However the connection's task stops, a panic in it included, the session slot is
    /// given back and the application told that the session ended: nothing else does either
    /// then, and every phone after it would be refused (453) until the receiver restarts.
    /// The session's tasks go with the sets that hold them.
    fn drop(&mut self) {
        self.release_active_slot();
        if !self.ended {
            self.ended = true;
            warn!(
                session = self.id.0,
                "the control connection's task stopped before it closed the connection"
            );
            self.ctx.emit(SessionEvent::Ended {
                session: self.id,
                reason: "the connection's task stopped: a panic in it, or the receiver stopping"
                    .into(),
            });
        }
    }
}

impl Control {
    #[allow(clippy::too_many_arguments)] // What the connection starts with, each its own.
    fn new(
        id: SessionId,
        ctx: Arc<Context>,
        peer: SocketAddr,
        local: SocketAddr,
        commands: mpsc::UnboundedSender<SessionCommand>,
        admission: Admission,
        silence_limit: Duration,
        setup_limit: Duration,
    ) -> Self {
        let now = Instant::now();
        Self {
            liveness: Liveness::new(now),
            silence_limit,
            id,
            ctx,
            peer,
            local,
            pair_setup: None,
            pair_verify: None,
            shared: None,
            encryptor: None,
            decryptor: None,
            session: None,
            streams: HashMap::new(),
            stream_tasks: JoinSet::new(),
            recorded: false,
            pending_event_commands: Vec::new(),
            screen_ready_pending: false,
            owns_active_slot: false,
            commands,
            last_stream_id: 0,
            told_playback: false,
            verified_controller: None,
            admission: Some(admission),
            setup_limit,
            setup_deadline: now.checked_add(setup_limit),
            dropped: false,
            shared_spent: false,
            mic_counters: HashMap::new(),
            mic_floor: 0,
            ended: false,
        }
    }

    async fn run(
        &mut self,
        stream: TcpStream,
        mut commands: mpsc::UnboundedReceiver<SessionCommand>,
    ) -> String {
        let (mut reader, mut writer) = stream.into_split();
        let mut decoder = rtsp::Decoder::new();
        decoder.set_max_body_len(self.max_body_len());
        let mut buffer = BytesMut::with_capacity(16 * 1024);
        let mut watchdog = tokio::time::interval(
            (self.silence_limit / 4).clamp(Duration::from_millis(10), Duration::from_secs(1)),
        );
        watchdog.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        loop {
            tokio::select! {
                read = reader.read_buf(&mut buffer) => {
                    match read {
                        Ok(0) => return "phone closed the connection".into(),
                        Ok(_) => self.liveness.heard(),
                        Err(err) => return format!("read error: {err}"),
                    }
                    let data = buffer.split();
                    if let Err(reason) = self.ingest(&data, &mut decoder) {
                        return reason;
                    }
                    loop {
                        let request = match decoder.next_message() {
                            Ok(Some(rtsp::Message::Request(request))) => request,
                            Ok(Some(rtsp::Message::Response(_))) => continue,
                            Ok(None) => break,
                            Err(err) => return format!("malformed request: {err}"),
                        };
                        let (response, after) = self.handle(&request).await;
                        let response = response.encode();
                        // A peer that reads no replies leaves this waiting for as long as it
                        // likes: a connection without a session is closed all the same.
                        tokio::select! {
                            written = write(&mut self.encryptor, &mut writer, &response) => {
                                if let Err(err) = written {
                                    return format!("write error: {err}");
                                }
                            }
                            unwanted = unwanted(self.admission.as_ref(), self.setup_deadline) => {
                                return self.close_unwanted(unwanted);
                            }
                        }
                        if let Some(reason) = self.after_response(after) {
                            return reason;
                        }
                        decoder.set_max_body_len(self.max_body_len());
                    }
                }
                // Never closed: `self.commands` is a sender too, so the session carries on
                // after the application drops every handle.
                Some(command) = commands.recv() => {
                    match command {
                        SessionCommand::Close => return "closed by the receiver".into(),
                        command => self.on_command(command).await,
                    }
                }
                unwanted = unwanted(self.admission.as_ref(), self.setup_deadline) => {
                    return self.close_unwanted(unwanted);
                }
                _ = watchdog.tick() => {
                    let silent = self.liveness.silent_for(Instant::now());
                    if self.watchdog_limit().is_some_and(|limit| silent >= limit) {
                        return format!(
                            "nothing from the phone for {:.1} s; it left without closing the connection",
                            silent.as_secs_f32()
                        );
                    }
                }
            }
        }
    }

    /// How long the phone may be silent before the session ends. Armed from the session
    /// SETUP, which takes the receiver's one session slot: a phone that vanishes after it
    /// would hold the slot for good. Before RECORD the phone may still wait on its user (a
    /// setup card on the iPhone) with nothing to send, so it gets longer.
    fn watchdog_limit(&self) -> Option<Duration> {
        if self.recorded {
            Some(self.silence_limit)
        } else if self.session.is_some() {
            Some(self.silence_limit.saturating_mul(PRE_RECORD_SILENCE_FACTOR))
        } else {
            None
        }
    }

    /// The largest request body the phone may send now ([`SESSIONLESS_MAX_BODY_LEN`] until
    /// this connection holds the session).
    fn max_body_len(&self) -> usize {
        if self.session.is_some() {
            usize::MAX
        } else {
            SESSIONLESS_MAX_BODY_LEN
        }
    }

    fn ingest(&mut self, data: &[u8], decoder: &mut rtsp::Decoder) -> Result<(), String> {
        match &mut self.decryptor {
            Some(decryptor) => {
                decryptor.extend(data);
                let plaintext = decryptor
                    .decrypt_available()
                    .map_err(|_| "control channel failed authentication".to_owned())?;
                decoder.extend(&plaintext);
            }
            None => decoder.extend(data),
        }
        Ok(())
    }

    /// Why the connection, without a session, is closed: see [`unwanted`].
    fn close_unwanted(&mut self, unwanted: Unwanted) -> String {
        match unwanted {
            Unwanted::Dropped => {
                self.dropped = true;
                format!(
                    "dropped to make room: more than {MAX_SESSIONLESS} connections without a session"
                )
            }
            Unwanted::Late => format!(
                "no session SETUP within {:.0} s of connecting",
                self.setup_limit.as_secs_f32()
            ),
        }
    }

    /// Does what `after` asks once its reply is out; a reason to close the connection if it
    /// asks for that.
    fn after_response(&mut self, after: After) -> Option<String> {
        match after {
            After::Nothing => {}
            After::Encrypt { shared, controller } => {
                let control = keys::control(&shared);
                self.encryptor = Some(Encryptor::new(*control.encrypt));
                self.decryptor = Some(Decryptor::new(*control.decrypt));
                self.shared = Some(shared);
                // Keys of their own.
                self.shared_spent = false;
                self.mic_counters.clear();
                self.mic_floor = 0;
                debug!(
                    session = self.id.0,
                    stored_pairing = controller.is_some(),
                    "control channel encrypted"
                );
                self.verified_controller.clone_from(&controller);
                // A transient pairing tells the application nothing: it gives no session.
                if let Some(controller) = controller {
                    if let Some(admission) = &self.admission {
                        admission.verified_stored();
                    }
                    self.ctx.emit(SessionEvent::Verified {
                        session: self.id,
                        controller: String::from_utf8_lossy(&controller).into_owned(),
                    });
                }
            }
            After::ScreenReady => {
                // Some phones wait for these before sending the first frame; harmless otherwise.
                // Before RECORD, once: they go out together then.
                if !self.screen_ready_pending {
                    self.queue_event_command(EventCommand::command("requestUI", None));
                    self.queue_event_command(EventCommand::command("forceKeyFrame", None));
                    self.screen_ready_pending = !self.recorded;
                }
            }
            After::Recorded => {
                self.recorded = true;
                self.screen_ready_pending = false;
                for command in std::mem::take(&mut self.pending_event_commands) {
                    self.forward_event_command(command);
                }
            }
            After::Close(reason) => return Some(reason),
        }
        None
    }

    async fn handle(&mut self, request: &Request) -> (Response, After) {
        let path = request.path().to_owned();
        let method = request.method.as_str();
        debug!(session = self.id.0, method, path, "request");
        if self.shared.is_none()
            && method != "OPTIONS"
            && !UNAUTHENTICATED_PATHS.contains(&path.as_str())
        {
            request_line!(
                self,
                warn,
                session = self.id.0,
                method,
                path,
                "request before pairing"
            );
            return (self.respond(request, 403), After::Nothing);
        }
        match (method, path.as_str()) {
            // A few hundred bytes from a phone. The session's connection may send larger
            // bodies, and the TLV8 decoder holds about 36 times a body of empty items.
            ("POST", "/pair-setup" | "/pair-verify" | "/auth-setup")
                if request.body.len() > SESSIONLESS_MAX_BODY_LEN =>
            {
                warn!(
                    session = self.id.0,
                    path,
                    len = request.body.len(),
                    "pairing request too large"
                );
                (self.respond(request, 400), After::Nothing)
            }
            ("POST", "/pair-setup") => self.pair_setup(request),
            ("POST", "/pair-verify") => self.pair_verify(request),
            ("POST", "/auth-setup") => (self.auth_setup(request), After::Nothing),
            ("GET" | "POST", "/info") => (self.info(request), After::Nothing),
            ("SETUP", _) => self.setup(request).await,
            ("RECORD", _) => self.record(request),
            ("TEARDOWN", _) => (self.teardown(request), After::Nothing),
            ("POST", "/command") => (self.phone_command(request), After::Nothing),
            ("POST", "/feedback") => (self.feedback(request), After::Nothing),
            ("POST", "/audioMode" | "/audio-mode") | ("SET_PARAMETER" | "FLUSH", _) => {
                (self.respond(request, 200), After::Nothing)
            }
            ("GET_PARAMETER", _) => (self.get_parameter(request), After::Nothing),
            ("OPTIONS", _) => (
                self.respond(request, 200).with_header(
                    "Public",
                    "ANNOUNCE, SETUP, RECORD, PAUSE, FLUSH, TEARDOWN, OPTIONS, POST, GET, PUT, \
                     GET_PARAMETER, SET_PARAMETER",
                ),
                After::Nothing,
            ),
            _ => {
                debug!(session = self.id.0, method, path, "unhandled request");
                (self.respond(request, 404), After::Nothing)
            }
        }
    }

    fn respond(&self, request: &Request, status: u16) -> Response {
        Response::to(request, status).with_header(
            "Server",
            format!("AirTunes/{}", self.ctx.info.source_version),
        )
    }

    /// `POST /pair-setup`. Anyone may run it with the fixed setup code, so a phone that has
    /// not paired before is stored only while the pairing window is open, and a transient
    /// pair-setup encrypts the connection but gives no session.
    fn pair_setup(&mut self, request: &Request) -> (Response, After) {
        let server = self.pair_setup.get_or_insert_with(|| {
            let window = self.ctx.pairing.clone();
            PairSetupServer::new(
                AIRPLAY_SETUP_CODE,
                self.ctx.identity.clone(),
                self.ctx.store.clone(),
                Some(self.ctx.coprocessor.clone()),
            )
            .with_new_controllers(move || window.is_open())
        });
        match server.handle(&request.body, &mut OsRng) {
            Ok(response) => {
                let after = match &response {
                    PairingResponse::Complete {
                        outcome: SetupOutcome::Transient { session_key },
                        ..
                    } => After::Encrypt {
                        shared: session_key.clone(),
                        controller: None,
                    },
                    PairingResponse::Complete {
                        outcome:
                            SetupOutcome::Paired {
                                controller_id,
                                public_key,
                                previous_key,
                            },
                        ..
                    } => {
                        if let Some(previous) = previous_key {
                            self.paired_again(controller_id, public_key, previous);
                        } else {
                            info!(
                                session = self.id.0,
                                controller = %String::from_utf8_lossy(controller_id),
                                key = carplay_hap::key_fingerprint(public_key),
                                "a phone that had not paired before paired"
                            );
                        }
                        After::Nothing
                    }
                    PairingResponse::Failed { reason, .. } => {
                        request_line!(self, warn, session = self.id.0, reason, "pair-setup failed");
                        After::Nothing
                    }
                    _ => After::Nothing,
                };
                if !matches!(response, PairingResponse::Continue(_)) {
                    self.pair_setup = None;
                }
                (
                    self.respond(request, 200)
                        .with_body(CONTENT_TYPE_TLV8, response.body().clone()),
                    after,
                )
            }
            Err(err) => {
                request_line!(self, warn, session = self.id.0, %err, "pair-setup rejected");
                self.pair_setup = None;
                (self.respond(request, 400), After::Nothing)
            }
        }
    }

    /// A stored phone ran pair-setup again, as an iPhone does on every connection,
    /// presenting `public_key`; `previous` was stored for it. Logged once per phone while the
    /// receiver runs, for the evidence a later decision needs: whether an iPhone keeps one
    /// long-term key per accessory. If it does, requiring that key would keep anyone who
    /// knows a paired phone's identifier from pairing in its name (`carplay-hap`'s
    /// `PairSetupServer` says where).
    fn paired_again(&self, controller: &[u8], public_key: &[u8; 32], previous: &[u8; 32]) {
        let first = self
            .ctx
            .pairing_again_logged
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .insert(controller.to_vec());
        let controller = String::from_utf8_lossy(controller);
        let (stored, presented) = (
            carplay_hap::key_fingerprint(previous),
            carplay_hap::key_fingerprint(public_key),
        );
        if !first {
            debug!(session = self.id.0, %controller, "a paired phone paired again");
        } else if public_key == previous {
            info!(
                session = self.id.0,
                %controller,
                key = stored,
                "a paired phone paired again with the long-term key stored for it (logged once \
                 per phone)"
            );
        } else {
            info!(
                session = self.id.0,
                %controller,
                stored_key = stored,
                presented_key = presented,
                "a paired phone paired again with another long-term key than the one stored for \
                 it, which it replaces (logged once per phone)"
            );
        }
    }

    fn pair_verify(&mut self, request: &Request) -> (Response, After) {
        let server = self.pair_verify.get_or_insert_with(|| {
            PairVerifyServer::new(self.ctx.identity.clone(), self.ctx.store.clone())
        });
        match server.handle(&request.body, &mut OsRng) {
            Ok(response) => {
                let after = match &response {
                    PairingResponse::Complete { outcome, .. } => {
                        // Anyone may pair with the fixed setup code, and then pair-verify
                        // again and again on one connection.
                        request_line!(
                            self,
                            info,
                            session = self.id.0,
                            controller = %String::from_utf8_lossy(&outcome.controller_id),
                            "pair-verify complete"
                        );
                        After::Encrypt {
                            shared: Zeroizing::new(outcome.shared_secret.to_vec()),
                            controller: Some(outcome.controller_id.clone()),
                        }
                    }
                    PairingResponse::Failed { reason, .. } => {
                        request_line!(
                            self,
                            warn,
                            session = self.id.0,
                            reason,
                            "pair-verify failed"
                        );
                        After::Nothing
                    }
                    PairingResponse::Continue(_) => After::Nothing,
                };
                if !matches!(response, PairingResponse::Continue(_)) {
                    self.pair_verify = None;
                }
                (
                    self.respond(request, 200)
                        .with_body(CONTENT_TYPE_TLV8, response.body().clone()),
                    after,
                )
            }
            Err(err) => {
                request_line!(self, warn, session = self.id.0, %err, "pair-verify rejected");
                self.pair_verify = None;
                (self.respond(request, 400), After::Nothing)
            }
        }
    }

    fn auth_setup(&mut self, request: &Request) -> Response {
        match mfi_sap::respond(&request.body, self.ctx.coprocessor.as_ref(), &mut OsRng) {
            Ok(body) => {
                request_line!(self, info, session = self.id.0, "MFi-SAP proof sent");
                self.respond(request, 200)
                    .with_body(CONTENT_TYPE_OCTETS, body)
            }
            Err(err) => {
                request_line!(self, warn, session = self.id.0, %err, "auth-setup rejected");
                self.respond(request, 400)
            }
        }
    }

    fn info(&self, request: &Request) -> Response {
        let qualifier_txt = parse_dictionary(&request.body)
            .ok()
            .and_then(|d| d.get("qualifier").and_then(Value::as_array).cloned())
            .is_some_and(|q| q.iter().any(|v| v.as_string() == Some("txtAirPlay")));
        let body = if qualifier_txt {
            let mut dict = Dictionary::new();
            dict.insert("txtAirPlay".into(), Value::Data(self.ctx.info.txt_wire()));
            dict
        } else {
            self.ctx.info.info_dictionary()
        };
        self.respond(request, 200)
            .with_body(CONTENT_TYPE_PLIST, dictionary_to_binary(body))
    }

    /// `POST /feedback`, about once a second: what each RTP audio stream is playing now,
    /// on the phone's clock, so it can line up a picture on its own screen with the sound
    /// ([`crate::playback`]). An empty 200 while nothing is heard or the clocks are not
    /// synchronized yet.
    fn feedback(&mut self, request: &Request) -> Response {
        let now = Instant::now();
        let phone_now = self
            .session
            .as_ref()
            .and_then(|s| s.clock.lock().ok().and_then(|clock| clock.phone_now()));
        let Some(phone_now) = phone_now else {
            return self.respond(request, 200);
        };
        let raw_ns =
            u64::try_from(now.duration_since(self.ctx.started).as_nanos()).unwrap_or(u64::MAX);
        let mut ids: Vec<&StreamId> = self.streams.keys().collect();
        ids.sort_unstable_by_key(|id| id.0);
        let entries: Vec<Value> = ids
            .into_iter()
            .filter_map(|id| {
                let entry = &self.streams[id];
                let (connection_id, sample_rate) = entry.audio.as_ref()?;
                let sample_time = self.ctx.playback.get(*id)?.at_time(now)?;
                Some(Value::Dictionary(playback::feedback_entry(
                    entry.stream_type,
                    connection_id,
                    *sample_rate,
                    sample_time,
                    phone_now,
                    raw_ns,
                )))
            })
            .collect();
        if entries.is_empty() {
            return self.respond(request, 200);
        }
        if !self.told_playback {
            self.told_playback = true;
            info!(session = self.id.0, streams = ?entries, "telling the phone what is heard");
        }
        let mut body = Dictionary::new();
        body.insert("streams".into(), Value::Array(entries));
        self.respond(request, 200)
            .with_body(CONTENT_TYPE_PLIST, dictionary_to_binary(body))
    }

    fn get_parameter(&self, request: &Request) -> Response {
        let asked = String::from_utf8_lossy(&request.body);
        if asked.trim() == "volume" {
            self.respond(request, 200)
                .with_body(CONTENT_TYPE_PARAMETERS, &b"volume: 0.000000\r\n"[..])
        } else {
            self.respond(request, 200)
        }
    }

    /// SETUP of the session or its streams. A second session on one shared secret is
    /// refused and the connection closed: the event channel's keys come from the shared
    /// secret alone, and both ends count its nonces from zero on each connection to it,
    /// so the receiver would encrypt the second
    /// session's commands under the nonces of the first's. Connecting again, the phone
    /// pair-verifies with a fresh secret.
    ///
    /// Only keys from pair-verify against a stored pairing set anything up (470 otherwise):
    /// anyone who reaches the port may pair transiently with the fixed setup code, and a
    /// session gives the screen, the sound, the car's microphone, touch and knob input and
    /// the iAP2 tunnel. A real iPhone never pairs transiently; it pair-verifies after its
    /// pair-setup on every connection.
    async fn setup(&mut self, request: &Request) -> (Response, After) {
        if !self.verified_against_store() {
            request_line!(
                self,
                warn,
                session = self.id.0,
                "a SETUP without pair-verify against a stored pairing; refused"
            );
            return (self.respond(request, 470), After::Nothing);
        }
        if self.session.is_none() && self.shared_spent {
            request_line!(
                self,
                warn,
                session = self.id.0,
                "a second session SETUP on the keys of the first; closing the connection"
            );
            return (
                self.respond(request, 455),
                After::Close(
                    "a second session SETUP on the keys of the first: the phone is to connect \
                     and pair-verify again"
                        .into(),
                ),
            );
        }
        let Ok(body) = parse_dictionary(&request.body) else {
            return (self.respond(request, 400), After::Nothing);
        };
        let mut response = Dictionary::new();
        if self.session.is_none() {
            match self.setup_session(&body).await {
                Ok(dict) => response.extend(dict),
                Err(status) => return (self.respond(request, status), After::Nothing),
            }
        }
        let mut after = After::Nothing;
        if let Some(streams) = body.get("streams").and_then(Value::as_array) {
            let mut described = Vec::new();
            for stream in streams.iter().filter_map(Value::as_dictionary) {
                match self.setup_stream(stream).await {
                    Ok(Some((dict, screen))) => {
                        if screen {
                            after = After::ScreenReady;
                        }
                        described.push(Value::Dictionary(dict));
                    }
                    Ok(None) => {}
                    Err(err) => {
                        warn!(session = self.id.0, %err, "stream SETUP failed");
                        return (self.respond(request, 500), After::Nothing);
                    }
                }
            }
            response.insert("streams".into(), Value::Array(described));
        }
        (
            self.respond(request, 200)
                .with_body(CONTENT_TYPE_PLIST, dictionary_to_binary(response)),
            after,
        )
    }

    /// Whether the control channel's keys come from pair-verify against a pairing that is
    /// still stored (Forget removes it while the phone may hold a connection).
    fn verified_against_store(&self) -> bool {
        self.verified_controller
            .as_ref()
            .is_some_and(|id| self.ctx.store.get(id).is_some())
    }

    async fn setup_session(&mut self, body: &Dictionary) -> Result<Dictionary, u16> {
        if !self.claim_active_slot() {
            request_line!(
                self,
                warn,
                session = self.id.0,
                "another CarPlay session is active"
            );
            return Err(453);
        }
        let started = self.start_session(body).await;
        if started.is_ok() {
            // Holding the session, it is not held to the bounds on connections without one,
            // also if it was dropped just now to make room.
            self.admission = None;
            self.setup_deadline = None;
        } else {
            // The watchdog is armed only with a session: kept now, the slot could stay
            // taken for as long as the connection lasts.
            self.release_active_slot();
        }
        started
    }

    /// Opens the session's sockets and tasks; the session slot is taken.
    async fn start_session(&mut self, body: &Dictionary) -> Result<Dictionary, u16> {
        let shared = self.shared.clone().ok_or(403u16)?;
        let phone = PhoneInfo {
            device_id: get_string(body, "deviceID"),
            name: get_string(body, "name"),
            model: get_string(body, "model"),
            os_version: get_string(body, "osVersion"),
            source_version: get_string(body, "sourceVersion"),
        };
        info!(session = self.id.0, ?phone, "session SETUP");
        self.ctx.emit(SessionEvent::Phone {
            session: self.id,
            info: phone,
        });

        let internal = |err: std::io::Error| {
            warn!(%err, "cannot bind session socket");
            500u16
        };
        let event_listener = net::tcp_listener_next_to(self.local)
            .await
            .map_err(internal)?;
        let timing_socket = net::udp_socket_next_to(self.local)
            .await
            .map_err(internal)?;
        let keep_alive_socket = net::udp_socket_next_to(self.local)
            .await
            .map_err(internal)?;
        let event_port = event_listener.local_addr().map_err(internal)?.port();
        let timing_port = timing_socket.local_addr().map_err(internal)?.port();
        let keep_alive_port = keep_alive_socket.local_addr().map_err(internal)?.port();

        let clock = Arc::new(Mutex::new(ClockSync::default()));
        let phone_timing = get_port(body, "timingPort").map(|p| SocketAddr::new(self.peer.ip(), p));
        let (event_commands, event_rx) = mpsc::unbounded_channel();
        let mut tasks = JoinSet::new();
        // From here no other session may use these keys.
        self.shared_spent = true;
        tasks.spawn(events::run_event_channel(
            event_listener,
            keys::events(&shared),
            self.id,
            self.ctx.clone(),
            event_rx,
        ));
        tasks.spawn(streams::run_timing(
            timing_socket,
            phone_timing,
            clock.clone(),
        ));
        tasks.spawn(streams::run_keep_alive(keep_alive_socket));

        let offered: Vec<String> = body
            .get("features")
            .and_then(Value::as_array)
            .map(|a| {
                a.iter()
                    .filter_map(Value::as_string)
                    .map(str::to_owned)
                    .collect()
            })
            .unwrap_or_default();
        let enabled: Vec<&String> = offered
            .iter()
            .filter(|f| SUPPORTED_CONTROLLER_FEATURES.contains(&f.as_str()))
            .collect();
        info!(session = self.id.0, ?offered, ?enabled, "session features");
        let enabled: Vec<Value> = enabled.into_iter().cloned().map(Value::String).collect();

        self.session = Some(SessionResources {
            event_commands,
            tasks,
            clock,
        });
        let mut response = Dictionary::new();
        response.insert("eventPort".into(), int(event_port));
        response.insert("timingPort".into(), int(timing_port));
        response.insert("keepAlivePort".into(), int(keep_alive_port));
        response.insert("enabledFeatures".into(), Value::Array(enabled));
        Ok(response)
    }

    fn claim_active_slot(&mut self) -> bool {
        let mut active = self
            .ctx
            .active_session
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        match *active {
            Some(other) if other != self.id => false,
            _ => {
                *active = Some(self.id);
                self.owns_active_slot = true;
                true
            }
        }
    }

    fn release_active_slot(&mut self) {
        if self.owns_active_slot {
            let mut active = self
                .ctx
                .active_session
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if *active == Some(self.id) {
                *active = None;
            }
            self.owns_active_slot = false;
        }
    }

    /// Sets up one stream; returns its response entry and whether it is the screen.
    async fn setup_stream(
        &mut self,
        stream: &Dictionary,
    ) -> std::io::Result<Option<(Dictionary, bool)>> {
        // The set keeps each task that has finished (torn down, or the phone hung up) until
        // it is joined, and a session may set up and tear down streams any number of times.
        while self.stream_tasks.try_join_next().is_some() {}
        let Some(shared) = self.shared.clone() else {
            return Ok(None);
        };
        let Some(kind) = get_i64(stream, "type") else {
            return Ok(None);
        };
        // The phone's ID, or one this receiver chooses and returns as `streamID`.
        let given = get_u64_bits(stream, "streamConnectionID");
        let id = StreamId(given.unwrap_or_else(|| {
            self.last_stream_id = self.last_stream_id.wrapping_add(1).max(1);
            u64::from(self.last_stream_id)
        }));
        if self.streams.len() >= MAX_STREAMS && !self.streams.contains_key(&id) {
            return Err(std::io::Error::other(format!(
                "the session already has {MAX_STREAMS} streams"
            )));
        }
        let stream_id = stream
            .get("streamConnectionID")
            .cloned()
            .unwrap_or_else(|| Value::Integer(id.0.into()));
        let keys = keys::data_stream(&shared, id.0);
        let mut response = Dictionary::new();
        response.insert("type".into(), int(kind));
        match kind {
            stream_type::MAIN_SCREEN | stream_type::ALT_SCREEN => {
                let listener = net::tcp_listener_next_to(self.local).await?;
                response.insert("dataPort".into(), int(listener.local_addr()?.port()));
                if let Some(uuid) = get_string(stream, "uuid") {
                    response.insert("uuid".into(), uuid.into());
                }
                self.replace_stream(id, kind);
                let task = self.stream_tasks.spawn(streams::run_screen(
                    listener,
                    *keys.decrypt,
                    self.id,
                    self.ctx.clone(),
                    self.commands.clone(),
                    self.liveness.clone(),
                ));
                self.streams.insert(
                    id,
                    StreamEntry {
                        stream_type: kind,
                        task,
                        mic: None,
                        iap2_tunnel: false,
                        audio: None,
                    },
                );
                info!(session = self.id.0, kind, "screen stream set up");
                Ok(Some((response, kind == stream_type::MAIN_SCREEN)))
            }
            stream_type::MAIN_AUDIO | stream_type::ALT_AUDIO | stream_type::MAIN_HIGH_AUDIO => {
                let format_bits = get_u64_bits(stream, "audioFormat").unwrap_or(0);
                // Everything the phone asked for, for field tests.
                info!(
                    session = self.id.0,
                    kind,
                    audio_type = get_string(stream, "audioType").as_deref(),
                    audio_format = format_args!("{format_bits:#x}"),
                    // In the order the stream reads them.
                    frames_per_packet =
                        get_i64(stream, "framesPerPacket").or_else(|| get_i64(stream, "spf")),
                    latency_ms = get_i64(stream, "audioLatencyMs"),
                    ct = get_i64(stream, "ct"),
                    phone_data_port = get_port(stream, "dataPort"),
                    client_id = get_string(stream, "clientID").as_deref(),
                    input = get_bool(stream, "input"),
                    redundancy = get_bool(stream, "supportsRTPPacketRedundancy"),
                    high_accuracy_timestamps = get_bool(stream, "supportsHighAccuracyTimestamps"),
                    vocoder = stream.get("vocoderInfo").is_some(),
                    "audio SETUP requested"
                );
                let Some(format) = audio_format::decode(format_bits) else {
                    warn!(session = self.id.0, format_bits, "unsupported audio format");
                    return Ok(None);
                };
                let data = Arc::new(net::udp_socket_next_to(self.local).await?);
                let control = net::udp_socket_next_to(self.local).await?;
                response.insert("dataPort".into(), int(data.local_addr()?.port()));
                response.insert("controlPort".into(), int(control.local_addr()?.port()));
                if let Some(raw) = stream.get("streamConnectionID") {
                    response.insert("streamConnectionID".into(), raw.clone());
                }
                let wants_microphone = get_bool(stream, "input").unwrap_or(false);
                let mic = match get_port(stream, "dataPort") {
                    Some(port) if wants_microphone => Some(MicSender::new(
                        data.clone(),
                        SocketAddr::new(self.peer.ip(), port),
                        *keys.encrypt,
                        kind,
                        self.mic_counter(id),
                    )),
                    _ => None,
                };
                let info = AudioStreamInfo {
                    id,
                    stream_type: kind,
                    audio_type: get_string(stream, "audioType").unwrap_or_else(|| "default".into()),
                    format,
                    frames_per_packet: get_i64(stream, "framesPerPacket")
                        .or_else(|| get_i64(stream, "spf"))
                        .and_then(|v| u32::try_from(v).ok()),
                    latency_ms: get_i64(stream, "audioLatencyMs")
                        .and_then(|v| u32::try_from(v).ok()),
                    wants_microphone: mic.is_some(),
                };
                info!(session = self.id.0, ?info, "audio stream set up");
                self.replace_stream(id, kind);
                let task = self.stream_tasks.spawn(streams::run_audio(
                    data,
                    control,
                    *keys.decrypt,
                    self.id,
                    id,
                    self.ctx.clone(),
                    self.liveness.clone(),
                ));
                self.streams.insert(
                    id,
                    StreamEntry {
                        stream_type: kind,
                        task,
                        mic,
                        iap2_tunnel: false,
                        audio: Some((stream_id, format.sample_rate)),
                    },
                );
                self.ctx.emit(SessionEvent::AudioStarted {
                    session: self.id,
                    stream: info,
                });
                Ok(Some((response, false)))
            }
            stream_type::DATA
                if get_string(stream, "clientTypeUUID")
                    .is_some_and(|uuid| uuid.eq_ignore_ascii_case(IAP2_TUNNEL_CLIENT_TYPE)) =>
            {
                // The tunnel's keys are salted with `seed` from the request, not the
                // connection ID.
                let seed = get_u64_bits(stream, "seed").unwrap_or(id.0);
                let keys = keys::data_stream(&shared, seed);
                let listener = net::tcp_listener_next_to(self.local).await?;
                response.insert("dataPort".into(), int(listener.local_addr()?.port()));
                // Required: without it iOS 27 repeats the SETUP every second.
                response.insert("streamID".into(), stream_id);
                self.replace_stream(id, kind);
                let task = self.stream_tasks.spawn(streams::run_iap2_tunnel(
                    listener,
                    keys.decrypt,
                    self.id,
                    self.ctx.clone(),
                ));
                self.streams.insert(
                    id,
                    StreamEntry {
                        stream_type: kind,
                        task,
                        mic: None,
                        iap2_tunnel: true,
                        audio: None,
                    },
                );
                info!(session = self.id.0, "iAP2 tunnel stream set up");
                debug!(
                    session = self.id.0,
                    ?stream,
                    ?response,
                    "iAP2 tunnel stream"
                );
                Ok(Some((response, false)))
            }
            _ => {
                // Other data streams and anything newer: accept the connection and drain it
                // so the phone does not stall, but do not use it.
                let listener = net::tcp_listener_next_to(self.local).await?;
                response.insert("dataPort".into(), int(listener.local_addr()?.port()));
                response.insert("streamID".into(), stream_id);
                self.replace_stream(id, kind);
                let task = self.stream_tasks.spawn(streams::run_drain(listener));
                self.streams.insert(
                    id,
                    StreamEntry {
                        stream_type: kind,
                        task,
                        mic: None,
                        iap2_tunnel: false,
                        audio: None,
                    },
                );
                debug!(
                    session = self.id.0,
                    kind,
                    client_type = get_string(stream, "clientTypeUUID"),
                    "data stream accepted and ignored"
                );
                Ok(Some((response, false)))
            }
        }
    }

    /// Where the nonce counter of a microphone stream `id` starts: past every nonce sent
    /// under its key (see [`Control::mic_counters`]).
    fn mic_counter(&self, id: StreamId) -> u64 {
        let live = self
            .streams
            .get(&id)
            .and_then(|entry| entry.mic.as_ref())
            .map(MicSender::next_counter);
        live.into_iter()
            .chain(self.mic_counters.get(&id).copied())
            .fold(self.mic_floor, u64::max)
    }

    /// Removes stream `id`, keeping where its microphone's nonces got to.
    fn take_stream(&mut self, id: StreamId) -> Option<StreamEntry> {
        let entry = self.streams.remove(&id)?;
        if let Some(mic) = &entry.mic {
            let next = mic.next_counter();
            if let Some(counter) = self.mic_counters.get_mut(&id) {
                *counter = (*counter).max(next);
            } else if self.mic_counters.len() < MAX_MIC_COUNTERS {
                self.mic_counters.insert(id, next);
            } else {
                self.mic_floor = self.mic_floor.max(next);
            }
        }
        Some(entry)
    }

    fn replace_stream(&mut self, id: StreamId, kind: i64) {
        if let Some(old) = self.take_stream(id) {
            old.task.abort();
        }
        // A new screen stream replaces any previous one of the same type.
        if kind == stream_type::MAIN_SCREEN || kind == stream_type::ALT_SCREEN {
            let stale: Vec<StreamId> = self
                .streams
                .iter()
                .filter(|(_, s)| s.stream_type == kind)
                .map(|(id, _)| *id)
                .collect();
            for id in stale {
                self.stop_stream(id);
            }
        }
    }

    fn stop_stream(&mut self, id: StreamId) {
        if let Some(entry) = self.take_stream(id) {
            entry.task.abort();
            let event = match entry.stream_type {
                stream_type::MAIN_SCREEN | stream_type::ALT_SCREEN => {
                    Some(SessionEvent::VideoStopped { session: self.id })
                }
                stream_type::MAIN_AUDIO | stream_type::ALT_AUDIO | stream_type::MAIN_HIGH_AUDIO => {
                    Some(SessionEvent::AudioStopped {
                        session: self.id,
                        stream: id,
                    })
                }
                _ if entry.iap2_tunnel => Some(SessionEvent::Iap2TunnelClosed { session: self.id }),
                _ => None,
            };
            if let Some(event) = event {
                self.ctx.emit(event);
            }
        }
    }

    /// Starts the session once the reply is out: event-channel commands go to the phone
    /// only after the RECORD reply.
    fn record(&mut self, request: &Request) -> (Response, After) {
        if self.session.is_none() {
            return (self.respond(request, 455), After::Nothing);
        }
        info!(session = self.id.0, "RECORD");
        (self.respond(request, 200), After::Recorded)
    }

    fn teardown(&mut self, request: &Request) -> Response {
        let body = parse_dictionary(&request.body).unwrap_or_default();
        let listed: Vec<Dictionary> = body
            .get("streams")
            .and_then(Value::as_array)
            .map(|a| a.iter().filter_map(Value::as_dictionary).cloned().collect())
            .unwrap_or_default();
        if listed.is_empty() {
            if self.session.is_some() {
                info!(session = self.id.0, "TEARDOWN of the whole session");
            } else {
                request_line!(
                    self,
                    info,
                    session = self.id.0,
                    "TEARDOWN without a session"
                );
            }
            self.end_session();
            // Without a session again, it is counted again; the setup deadline, met, stays off.
            if self.admission.is_none() {
                self.admission = Some(self.ctx.sessionless.admit(
                    self.id,
                    self.peer.ip(),
                    self.verified_controller.is_some(),
                ));
            }
        } else {
            for stream in listed {
                let by_id = get_u64_bits(&stream, "streamConnectionID")
                    .or_else(|| get_u64_bits(&stream, "streamID"))
                    .map(StreamId);
                let kind = get_i64(&stream, "type");
                let doomed: Vec<StreamId> = self
                    .streams
                    .iter()
                    .filter(|(id, entry)| match by_id {
                        Some(wanted) => **id == wanted,
                        None => Some(entry.stream_type) == kind,
                    })
                    .map(|(id, _)| *id)
                    .collect();
                for id in doomed {
                    debug!(session = self.id.0, ?id, "TEARDOWN stream");
                    self.stop_stream(id);
                }
            }
        }
        self.respond(request, 200)
    }

    /// `POST /command`: a phone's command, from the connection holding the session only. A
    /// phone sends them once its session is set up; anyone may
    /// pair transiently with the fixed setup code, and the application acts on some whichever
    /// connection they come from (`disableBluetooth` drops the phone it names from
    /// Bluetooth).
    fn phone_command(&mut self, request: &Request) -> Response {
        if self.session.is_none() {
            request_line!(
                self,
                info,
                session = self.id.0,
                "a phone command without a session; ignored"
            );
            return self.respond(request, 455);
        }
        match parse_dictionary(&request.body) {
            Ok(dict) => {
                handle_phone_command(self.id, &self.ctx, &dict);
                self.respond(request, 200)
            }
            Err(_) => self.respond(request, 400),
        }
    }

    async fn on_command(&mut self, command: SessionCommand) {
        match command {
            SessionCommand::HidReport {
                device_uuid,
                report,
            } => {
                let mut params = Dictionary::new();
                params.insert("type".into(), "hidSendReport".into());
                params.insert("uuid".into(), device_uuid.into());
                params.insert("hidReport".into(), Value::Data(report));
                if let Some(now) = self
                    .session
                    .as_ref()
                    .and_then(|s| s.clock.lock().ok().and_then(|c| c.phone_now()))
                {
                    params.insert("timestamp".into(), Value::Integer(now.0.into()));
                }
                // hidSendReport is the one command sent flat, without a params wrapper.
                self.queue_event_command(EventCommand::Raw(params));
            }
            SessionCommand::RequestUi { url } => {
                let params = url.map(|url| {
                    let mut d = Dictionary::new();
                    d.insert("url".into(), url.into());
                    d
                });
                self.queue_event_command(EventCommand::command("requestUI", params));
            }
            SessionCommand::ForceKeyFrame => {
                self.queue_event_command(EventCommand::command("forceKeyFrame", None));
            }
            SessionCommand::RequestSiri(action) => {
                let mut d = Dictionary::new();
                d.insert("siriAction".into(), int(action as u8));
                self.queue_event_command(EventCommand::command("requestSiri", Some(d)));
            }
            SessionCommand::SetNightMode(night) => {
                let mut d = Dictionary::new();
                d.insert("nightMode".into(), night.into());
                self.queue_event_command(EventCommand::command("setNightMode", Some(d)));
            }
            SessionCommand::ChangeModes(params) => {
                self.queue_event_command(EventCommand::command("changeModes", Some(params)));
            }
            SessionCommand::Iap2Data(data) => {
                // Even with the tunnel open: the phone reads iAP2 only from these commands
                // and writes it only to the tunnel (iOS 27).
                let mut d = Dictionary::new();
                d.insert("data".into(), Value::Data(data.to_vec()));
                self.queue_event_command(EventCommand::command("iAPSendMessage", Some(d)));
            }
            SessionCommand::Microphone {
                stream,
                payload,
                frames,
            } => {
                if let Some(mic) = self.streams.get_mut(&stream).and_then(|s| s.mic.as_mut())
                    && let Err(err) = mic.send(&payload, frames).await
                {
                    debug!(session = self.id.0, %err, "microphone packet not sent");
                }
            }
            SessionCommand::MicrophoneGap { stream, frames } => {
                if let Some(mic) = self.streams.get_mut(&stream).and_then(|s| s.mic.as_mut()) {
                    mic.skip(frames);
                }
            }
            SessionCommand::Close => {}
        }
    }

    fn queue_event_command(&mut self, command: EventCommand) {
        if self.recorded {
            self.forward_event_command(command);
        } else {
            self.pending_event_commands.push(command);
        }
    }

    fn forward_event_command(&mut self, command: EventCommand) {
        if let Some(session) = &self.session {
            let _ = session.event_commands.send(command);
        }
    }

    fn end_session(&mut self) {
        let ids: Vec<StreamId> = self.streams.keys().copied().collect();
        for id in ids {
            self.stop_stream(id);
        }
        self.stream_tasks.abort_all();
        if let Some(mut session) = self.session.take() {
            session.tasks.abort_all();
        }
        self.recorded = false;
        self.pending_event_commands.clear();
        self.screen_ready_pending = false;
        self.release_active_slot();
    }
}

/// Writes `bytes` to the phone, encrypted once the control channel is.
async fn write(
    encryptor: &mut Option<Encryptor>,
    writer: &mut OwnedWriteHalf,
    bytes: &[u8],
) -> std::io::Result<()> {
    match encryptor {
        Some(encryptor) => writer.write_all(&encryptor.encrypt(bytes)).await,
        None => writer.write_all(bytes).await,
    }
}

/// Why a connection without a session is closed.
#[derive(Debug, Clone, Copy)]
enum Unwanted {
    /// Dropped to make room for another.
    Dropped,
    /// It has not set up a session by its deadline.
    Late,
}

/// Completes once a connection without a session is to be closed: `admission` was dropped
/// to make room for another, or `deadline` passed. Never while it holds a session, which has
/// neither.
async fn unwanted(admission: Option<&Admission>, deadline: Option<Instant>) -> Unwanted {
    let dropped = async {
        match admission {
            Some(admission) => admission.dropped().await,
            None => std::future::pending().await,
        }
    };
    let late = async {
        match deadline {
            Some(at) => tokio::time::sleep_until(at.into()).await,
            None => std::future::pending().await,
        }
    };
    tokio::select! {
        () = dropped => Unwanted::Dropped,
        () = late => Unwanted::Late,
    }
}

/// Handles a `/command` from the phone (on either the control or the event channel).
pub(super) fn handle_phone_command(id: SessionId, ctx: &Context, dict: &Dictionary) {
    let kind = get_string(dict, "type").unwrap_or_default();
    let params = dict
        .get("params")
        .and_then(Value::as_dictionary)
        .cloned()
        .unwrap_or_default();
    debug!(session = id.0, kind, "phone command");
    let event = match kind.as_str() {
        "modesChanged" => Some(SessionEvent::ModesChanged {
            session: id,
            modes: params,
        }),
        "disableBluetooth" => {
            get_string(&params, "deviceID").map(|device_id| SessionEvent::DisableBluetooth {
                session: id,
                device_id,
            })
        }
        "duckAudio" => Some(SessionEvent::DuckAudio {
            session: id,
            duration_ms: get_f64(&params, "durationMs").unwrap_or(0.0),
            volume_db: get_f64(&params, "volume").unwrap_or(-12.0),
        }),
        "unduckAudio" => Some(SessionEvent::UnduckAudio {
            session: id,
            duration_ms: get_f64(&params, "durationMs").unwrap_or(0.0),
        }),
        "requestUI" => Some(SessionEvent::RequestUi {
            session: id,
            url: get_string(&params, "url"),
        }),
        "iAPSendMessage" => {
            params
                .get("data")
                .and_then(Value::as_data)
                .map(|data| SessionEvent::Iap2Data {
                    session: id,
                    data: Bytes::copy_from_slice(data),
                })
        }
        _ => {
            debug!(
                session = id.0,
                kind,
                ?params,
                "phone command not handled; passed on"
            );
            Some(SessionEvent::PhoneCommand {
                session: id,
                kind,
                params,
            })
        }
    };
    if let Some(event) = event {
        ctx.emit(event);
    }
}

/// Largest request body on a control connection without a session. What a phone sends
/// before its session SETUP (pairing, `/auth-setup`, the SETUP itself) is a few hundred
/// bytes; only the connection holding the session may send up to the codec's 16 MiB
/// (corner-mask PNGs in SET_PARAMETER). Otherwise every connection that never sets up a
/// session could make the receiver hold 16 MiB: anyone who reaches the port may open them
/// (eight at once, [`MAX_SESSIONLESS`]), and pair transiently with the fixed setup code.
/// Pairing and `/auth-setup` requests are held to it on every connection.
const SESSIONLESS_MAX_BODY_LEN: usize = 64 * 1024;

/// How long to wait for the phone to connect to a port we advertised.
pub(super) const ACCEPT_TIMEOUT: Duration = Duration::from_secs(30);

/// TCP keepalive on the control connection: the first probe after this long without traffic.
const KEEPALIVE_IDLE: Duration = Duration::from_secs(15);
/// Time between unanswered probes.
const KEEPALIVE_INTERVAL: Duration = Duration::from_secs(5);
/// Unanswered probes before the connection is closed.
const KEEPALIVE_PROBES: u32 = 3;
/// How long after the last traffic the probes give up, and how long data the receiver sent
/// may go unacknowledged: 30 s.
#[cfg(any(target_os = "linux", target_os = "android"))]
const KEEPALIVE_GIVE_UP: Duration =
    KEEPALIVE_IDLE.saturating_add(KEEPALIVE_INTERVAL.saturating_mul(KEEPALIVE_PROBES));

/// Turns on TCP keepalive for a control connection. A phone that leaves the network without
/// closing its connections (out of range, Wi-Fi turned off) never sends anything again; without
/// a session no silence watchdog covers its connection, so without probes it would stay open
/// until [`SETUP_DEADLINE`] (or, once its session was torn down, until the receiver stops).
/// With them the read fails about 30 s after the last traffic
/// and the connection closes. A phone that is still there answers the probes from its TCP
/// stack, however long it waits on its user.
///
/// Linux sends no probes while data it sent is unacknowledged, so a phone that left with a
/// reply in flight would be given up only after the retransmissions run out (about 15
/// minutes). On Linux and Android `TCP_USER_TIMEOUT` gives up on unacknowledged data after
/// the same 30 s.
fn keep_alive(stream: &TcpStream) -> std::io::Result<()> {
    let keepalive = TcpKeepalive::new()
        .with_time(KEEPALIVE_IDLE)
        .with_interval(KEEPALIVE_INTERVAL)
        .with_retries(KEEPALIVE_PROBES);
    let socket = SockRef::from(stream);
    socket.set_tcp_keepalive(&keepalive)?;
    #[cfg(any(target_os = "linux", target_os = "android"))]
    socket.set_tcp_user_timeout(Some(KEEPALIVE_GIVE_UP))?;
    Ok(())
}

/// How long after it is accepted a control connection may go without setting up a session.
/// A phone goes from connecting to session SETUP in well under a second (pairing, then
/// `/auth-setup`); this leaves room for a slow one.
pub(crate) const SETUP_DEADLINE: Duration = Duration::from_secs(60);

/// Between session SETUP and RECORD a session may be silent this many times the silence
/// limit (60 s by default) before it ends.
const PRE_RECORD_SILENCE_FACTOR: u32 = 4;

/// Most streams a session may have at once. A phone has one for each audio type it plays
/// (six of type 100, two of 101, one of 102), a screen or two and a few data streams. Each
/// audio stream holds two sockets and a task until it is torn down, so a phone setting up
/// streams without end would run the receiver out of file descriptors.
const MAX_STREAMS: usize = 32;

/// Most microphone streams whose nonce counters are kept one by one ([`Control::mic_counters`]).
const MAX_MIC_COUNTERS: usize = 64;

#[cfg(test)]
mod tests {
    use super::*;
    use crate::playback::PlaybackClock;
    use crate::session::PHONE_SILENCE_LIMIT;
    use carplay_hap::{AccessoryIdentity, ControllerPairing, MemoryPairingStore, PairingStore};

    /// The paired phone [`verified`] verified as.
    const PHONE: &[u8] = b"phone";

    /// A control connection that has been through pair-verify against a stored pairing,
    /// without a socket. The pairing window is closed.
    fn verified() -> (Control, mpsc::UnboundedReceiver<SessionEvent>) {
        let (events, events_rx) = mpsc::unbounded_channel();
        let store = Arc::new(MemoryPairingStore::new());
        store
            .put(ControllerPairing {
                id: PHONE.to_vec(),
                public_key: ed25519_dalek::SigningKey::from_bytes(&[3; 32])
                    .verifying_key()
                    .to_bytes(),
                admin: true,
            })
            .unwrap();
        let ctx = Arc::new(Context {
            info: crate::info::tests::sample(),
            identity: Arc::new(AccessoryIdentity::new("ID", [7u8; 32])),
            store,
            coprocessor: Arc::new(carplay_mfi::testing::coprocessor()),
            pairing: crate::PairingWindow::default(),
            pairing_again_logged: Mutex::default(),
            events,
            active_session: Mutex::new(None),
            sessionless: Arc::default(),
            playback: Arc::new(PlaybackClock::default()),
            started: Instant::now(),
        });
        let loopback = SocketAddr::from(([127, 0, 0, 1], 7000));
        let (commands, _) = mpsc::unbounded_channel();
        let admission = ctx.sessionless.admit(SessionId(1), loopback.ip(), false);
        let mut control = Control::new(
            SessionId(1),
            ctx,
            loopback,
            loopback,
            commands,
            admission,
            PHONE_SILENCE_LIMIT,
            SETUP_DEADLINE,
        );
        control.shared = Some(Zeroizing::new(vec![1; 32]));
        control.verified_controller = Some(PHONE.to_vec());
        (control, events_rx)
    }

    fn request(method: &str, body: Dictionary) -> Request {
        Request::new(method, "rtsp://127.0.0.1/1", "RTSP/1.0")
            .with_body(CONTENT_TYPE_PLIST, dictionary_to_binary(body))
    }

    fn streams(stream: Dictionary) -> Dictionary {
        let mut body = Dictionary::new();
        body.insert("streams".into(), Value::Array(vec![stream.into()]));
        body
    }

    /// The control connection probes a phone that has gone quiet: first after 15 s, then
    /// every 5 s, closing after 3 unanswered probes; data it sent may go unacknowledged for
    /// as long (Linux and Android).
    #[tokio::test]
    async fn the_control_connection_probes_a_quiet_phone() {
        let listener = tokio::net::TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, 0))
            .await
            .unwrap();
        let address = listener.local_addr().unwrap();
        let (_phone, accepted) = tokio::join!(TcpStream::connect(address), listener.accept());
        let (stream, _) = accepted.unwrap();
        keep_alive(&stream).unwrap();
        let socket = SockRef::from(&stream);
        assert!(socket.keepalive().unwrap());
        assert_eq!(socket.tcp_keepalive_time().unwrap(), KEEPALIVE_IDLE);
        assert_eq!(socket.tcp_keepalive_interval().unwrap(), KEEPALIVE_INTERVAL);
        assert_eq!(socket.tcp_keepalive_retries().unwrap(), KEEPALIVE_PROBES);
        #[cfg(any(target_os = "linux", target_os = "android"))]
        {
            assert_eq!(KEEPALIVE_GIVE_UP, Duration::from_secs(30));
            assert_eq!(socket.tcp_user_timeout().unwrap(), Some(KEEPALIVE_GIVE_UP));
        }
    }

    /// Commands the application sent before RECORD go to the phone once the RECORD reply
    /// has been written, not while it is
    /// being built: the event channel's task could send them first.
    #[tokio::test]
    async fn commands_queued_before_record_follow_its_reply() {
        let (mut control, _events) = verified();
        let (response, _) = control.handle(&request("SETUP", Dictionary::new())).await;
        assert_eq!(response.status, 200);
        // Stands in for the event channel.
        let (event_commands, mut sent) = mpsc::unbounded_channel();
        control.session.as_mut().unwrap().event_commands = event_commands;
        control.on_command(SessionCommand::ForceKeyFrame).await;

        let (response, after) = control.handle(&request("RECORD", Dictionary::new())).await;
        assert_eq!(response.status, 200);
        assert!(sent.try_recv().is_err(), "sent before the RECORD reply");
        control.after_response(after);
        let EventCommand::Raw(body) = sent.try_recv().expect("sent after the RECORD reply");
        assert_eq!(
            body.get("type").and_then(Value::as_string),
            Some("forceKeyFrame")
        );
        // Once the session runs, a command goes straight out.
        control.on_command(SessionCommand::ForceKeyFrame).await;
        assert!(sent.try_recv().is_ok());
        control.end_session();
    }

    /// The requestUI and forceKeyFrame a screen SETUP asks for wait for RECORD once, however
    /// often the phone sets up its screen before it: they were queued again each time, so a
    /// phone repeating the SETUP grew the queue for as long as it went on.
    #[tokio::test]
    async fn screen_setups_before_record_queue_their_commands_once() {
        let (mut control, _events) = verified();
        let (response, _) = control.handle(&request("SETUP", Dictionary::new())).await;
        assert_eq!(response.status, 200);
        let (event_commands, mut sent) = mpsc::unbounded_channel();
        control.session.as_mut().unwrap().event_commands = event_commands;
        let mut screen = Dictionary::new();
        screen.insert("type".into(), int(stream_type::MAIN_SCREEN));
        screen.insert("streamConnectionID".into(), int(7));
        let kinds = |sent: &mut mpsc::UnboundedReceiver<EventCommand>| {
            std::iter::from_fn(|| sent.try_recv().ok())
                .map(|EventCommand::Raw(body)| get_string(&body, "type").unwrap_or_default())
                .collect::<Vec<_>>()
        };
        for _ in 0..5 {
            let (response, after) = control
                .handle(&request("SETUP", streams(screen.clone())))
                .await;
            assert_eq!(response.status, 200);
            control.after_response(after);
        }
        assert_eq!(control.pending_event_commands.len(), 2);
        let (_, after) = control.handle(&request("RECORD", Dictionary::new())).await;
        control.after_response(after);
        assert_eq!(kinds(&mut sent), ["requestUI", "forceKeyFrame"]);
        // Once the session runs, each screen SETUP asks again.
        for _ in 0..2 {
            let (_, after) = control
                .handle(&request("SETUP", streams(screen.clone())))
                .await;
            control.after_response(after);
        }
        assert_eq!(
            kinds(&mut sent),
            ["requestUI", "forceKeyFrame", "requestUI", "forceKeyFrame"]
        );
        control.end_session();
    }

    /// Pairing messages are a few hundred bytes: one over 64 KiB is refused unread, also on
    /// the session's connection, which may send larger bodies. Its TLV8 decoder holds about
    /// 36 bytes for every 2-byte empty item: 604 MB for a 16 MiB body.
    #[tokio::test]
    async fn pairing_bodies_over_64_kib_are_refused_unread() {
        let (mut control, _events) = verified();
        // M1 (state 1, method 0), then empty items of a type it does not read.
        let m1 = |len: usize| {
            let mut body = vec![6u8, 1, 1, 0, 1, 0];
            while body.len() + 2 <= len {
                body.extend([0x12, 0]);
            }
            Request::new("POST", "/pair-setup", "RTSP/1.0").with_body(CONTENT_TYPE_TLV8, body)
        };
        let (response, _) = control.handle(&m1(SESSIONLESS_MAX_BODY_LEN)).await;
        assert_eq!(response.status, 200);
        control.pair_setup = None;
        let (response, _) = control.handle(&m1(SESSIONLESS_MAX_BODY_LEN + 2)).await;
        assert_eq!(response.status, 400);
        for path in ["/pair-verify", "/auth-setup"] {
            let request = Request::new("POST", path, "RTSP/1.0")
                .with_body(CONTENT_TYPE_OCTETS, vec![0; SESSIONLESS_MAX_BODY_LEN + 1]);
            assert_eq!(control.handle(&request).await.0.status, 400, "{path}");
        }
    }

    /// A connection dropped to make room just before its session SETUP succeeds keeps the
    /// session, and its place, given up, is not dropped again once the session is torn
    /// down: counted again then, it is not closed for the earlier drop.
    #[tokio::test]
    async fn a_drop_just_before_the_session_setup_does_not_outlast_it() {
        let (mut control, _events) = verified();
        let ip = control.peer.ip();
        // Eight more: the oldest, this one, is dropped.
        let _others: Vec<_> = (2..=9)
            .map(|id| control.ctx.sessionless.admit(SessionId(id), ip, false))
            .collect();
        let (response, _) = control.handle(&request("SETUP", Dictionary::new())).await;
        assert_eq!(response.status, 200);
        assert!(control.admission.is_none());
        let (response, _) = control
            .handle(&request("TEARDOWN", Dictionary::new()))
            .await;
        assert_eq!(response.status, 200);
        assert!(control.admission.is_some(), "counted again");
        let unwanted = unwanted(control.admission.as_ref(), control.setup_deadline);
        assert!(
            tokio::time::timeout(Duration::from_millis(50), unwanted)
                .await
                .is_err(),
            "closed for the earlier drop"
        );
    }

    /// Anyone may send requests before pairing, or pairing requests, without end: past a
    /// few, the lines about them go at debug and are summed up.
    #[tokio::test]
    async fn lines_about_requests_anyone_may_send_are_held_back() {
        let (mut control, _events) = verified();
        control.shared = None;
        for _ in 0..10 {
            let info = Request::new("GET", "/info", "RTSP/1.0");
            assert_eq!(control.handle(&info).await.0.status, 403);
            let garbage = Request::new("POST", "/pair-verify", "RTSP/1.0")
                .with_body(CONTENT_TYPE_TLV8, vec![0xFF]);
            assert_eq!(control.handle(&garbage).await.0.status, 400);
        }
        assert_eq!(control.ctx.sessionless.log.held_back(), [0, 0, 0, 0, 4]);
    }

    /// The lines logged at info or above while `f` runs on this thread: level and message.
    async fn loud_lines<F: Future>(f: F) -> (F::Output, Vec<(tracing::Level, String)>) {
        use tracing_subscriber::layer::SubscriberExt as _;

        struct Lines(Arc<Mutex<Vec<(tracing::Level, String)>>>);
        impl<S: tracing::Subscriber> tracing_subscriber::Layer<S> for Lines {
            fn on_event(
                &self,
                event: &tracing::Event<'_>,
                _: tracing_subscriber::layer::Context<'_, S>,
            ) {
                struct Message<'a>(&'a mut String);
                impl tracing::field::Visit for Message<'_> {
                    fn record_debug(
                        &mut self,
                        field: &tracing::field::Field,
                        value: &dyn std::fmt::Debug,
                    ) {
                        if field.name() == "message" {
                            *self.0 = format!("{value:?}");
                        }
                    }
                }
                let level = *event.metadata().level();
                if level <= tracing::Level::INFO {
                    let mut message = String::new();
                    event.record(&mut Message(&mut message));
                    self.0.lock().unwrap().push((level, message));
                }
            }
        }
        let lines = Arc::new(Mutex::new(Vec::new()));
        let _default = tracing::subscriber::set_default(
            tracing_subscriber::registry().with(Lines(lines.clone())),
        );
        let output = f.await;
        let lines = std::mem::take(&mut *lines.lock().unwrap());
        (output, lines)
    }

    /// Anyone may fail pair-setup (the wrong setup code) or pair-verify (a controller the
    /// receiver does not know) without end: each failure is one line at warn, through the
    /// same limit as the others. carplay-hap logged one of its own at warn too, outside it.
    #[tokio::test]
    async fn a_failed_pairing_is_one_line_through_the_limit() {
        use carplay_hap::tlv8::{Tlv8, TlvType};

        let (mut control, _events) = verified();
        control.shared = None;
        let post = |path: &str, body: Tlv8| {
            Request::new("POST", path, "RTSP/1.0").with_body(CONTENT_TYPE_TLV8, body.encode())
        };
        let failed = |response: &Response| {
            Tlv8::decode(&response.body)
                .ok()
                .and_then(|tlv| tlv.get_u8(TlvType::Error))
                .is_some()
        };
        let ((), lines) = loud_lines(async {
            for _ in 0..10 {
                let m1 = Tlv8::new()
                    .with_u8(TlvType::State, 1)
                    .with_u8(TlvType::Method, 0);
                let (response, _) = control.handle(&post("/pair-setup", m1)).await;
                assert_eq!(response.status, 200);
                let m3 = Tlv8::new()
                    .with_u8(TlvType::State, 3)
                    .with(TlvType::PublicKey, [1u8; 384])
                    .with(TlvType::Proof, [0u8; 64]);
                let (response, _) = control.handle(&post("/pair-setup", m3)).await;
                assert!(response.status == 200 && failed(&response));

                // The X25519 base point, a public key like any other.
                let mut public = [0u8; 32];
                public[0] = 9;
                let m1 = Tlv8::new()
                    .with_u8(TlvType::State, 1)
                    .with(TlvType::PublicKey, public);
                let (response, _) = control.handle(&post("/pair-verify", m1)).await;
                assert_eq!(response.status, 200);
                let m3 = Tlv8::new()
                    .with_u8(TlvType::State, 3)
                    .with(TlvType::EncryptedData, [0u8; 32]);
                let (response, _) = control.handle(&post("/pair-verify", m3)).await;
                assert!(response.status == 200 && failed(&response));
            }
        })
        .await;
        let expected: Vec<_> = ["pair-setup failed", "pair-verify failed"]
            .iter()
            .cycle()
            .take(16)
            .map(|line| (tracing::Level::WARN, (*line).to_owned()))
            .collect();
        assert_eq!(lines, expected);
        assert_eq!(control.ctx.sessionless.log.held_back(), [0, 0, 0, 0, 4]);
    }

    /// Anyone may pair with the fixed setup code, then pair-verify without end, also on one
    /// connection: past a few, the lines about it go at debug. Each wrote a line at info.
    #[tokio::test]
    async fn lines_about_pair_verify_again_and_again_are_held_back() {
        use carplay_hap::client::PairVerifyClient;

        let (mut control, _events) = verified();
        control.shared = None;
        control.verified_controller = None;
        // The stored phone's key.
        let key = ed25519_dalek::SigningKey::from_bytes(&[3; 32]);
        let accessory = control.ctx.identity.public_key().to_bytes();
        let post = |body: Bytes| {
            Request::new("POST", "/pair-verify", "RTSP/1.0").with_body(CONTENT_TYPE_TLV8, body)
        };
        for _ in 0..20 {
            let mut phone = PairVerifyClient::new("phone", key.clone(), accessory, &mut OsRng);
            let (m2, _) = control.handle(&post(phone.m1())).await;
            let m3 = phone.m3(&m2.body).unwrap();
            let (m4, after) = control.handle(&post(m3)).await;
            phone.finish(&m4.body).unwrap();
            assert!(control.after_response(after).is_none());
        }
        assert_eq!(control.verified_controller.as_deref(), Some(PHONE));
        assert_eq!(control.ctx.sessionless.log.held_back(), [0, 0, 0, 0, 4]);
    }

    /// So may anyone paired transiently send TEARDOWN on a connection without a session:
    /// each wrote a line at info.
    #[tokio::test]
    async fn lines_about_teardowns_without_a_session_are_held_back() {
        let (mut control, _events) = verified();
        for _ in 0..20 {
            let (response, _) = control
                .handle(&request("TEARDOWN", Dictionary::new()))
                .await;
            assert_eq!(response.status, 200);
        }
        assert_eq!(control.ctx.sessionless.log.held_back(), [0, 0, 0, 0, 4]);
        // The session's own TEARDOWN is the session's line.
        let (response, _) = control.handle(&request("SETUP", Dictionary::new())).await;
        assert_eq!(response.status, 200);
        let (response, _) = control
            .handle(&request("TEARDOWN", Dictionary::new()))
            .await;
        assert_eq!(response.status, 200);
        assert_eq!(control.ctx.sessionless.log.held_back(), [0, 0, 0, 0, 4]);
    }

    /// A phone's commands come from the connection holding the session: one without a session
    /// (anyone paired transiently) had its `disableBluetooth` passed on, which drops the phone
    /// it names from Bluetooth.
    #[tokio::test]
    async fn phone_commands_need_the_session() {
        let (mut control, mut events) = verified();
        let mut params = Dictionary::new();
        params.insert("deviceID".into(), "AA:BB:CC:DD:EE:FF".into());
        let mut body = Dictionary::new();
        body.insert("type".into(), "disableBluetooth".into());
        body.insert("params".into(), Value::Dictionary(params));
        let command = Request::new("POST", "/command", "RTSP/1.0")
            .with_body(CONTENT_TYPE_PLIST, dictionary_to_binary(body));
        let passed_on = |events: &mut mpsc::UnboundedReceiver<SessionEvent>| {
            std::iter::from_fn(|| events.try_recv().ok())
                .any(|event| matches!(event, SessionEvent::DisableBluetooth { .. }))
        };
        assert_eq!(control.handle(&command).await.0.status, 455);
        assert!(!passed_on(&mut events));
        let (response, _) = control.handle(&request("SETUP", Dictionary::new())).await;
        assert_eq!(response.status, 200);
        assert_eq!(control.handle(&command).await.0.status, 200);
        assert!(passed_on(&mut events));
        control.end_session();
    }

    /// The event channel's keys come from the shared secret alone: a second session SETUP
    /// on one is refused and the connection closed (see [`Control::setup`]). With a shared
    /// secret of its own, from pairing again, a session may be set up again.
    #[tokio::test]
    async fn a_second_session_on_the_same_keys_closes_the_connection() {
        let (mut control, _events) = verified();
        for (status, closed) in [(200, false), (455, true)] {
            let (response, after) = control.handle(&request("SETUP", Dictionary::new())).await;
            assert_eq!(response.status, status);
            assert_eq!(control.after_response(after).is_some(), closed);
            let (response, _) = control
                .handle(&request("TEARDOWN", Dictionary::new()))
                .await;
            assert_eq!(response.status, 200);
        }
        assert!(control.session.is_none());
        control.after_response(After::Encrypt {
            shared: Zeroizing::new(vec![2; 32]),
            controller: Some(PHONE.to_vec()),
        });
        let (response, after) = control.handle(&request("SETUP", Dictionary::new())).await;
        assert_eq!(response.status, 200);
        assert!(control.after_response(after).is_none());
        control.end_session();
    }

    /// A microphone stream set up again under the same `streamConnectionID`, at once or
    /// after its TEARDOWN, has the same key: its nonces carry on. They started over at zero,
    /// sealing its packets under the nonces of the earlier ones.
    #[tokio::test]
    async fn a_microphone_stream_set_up_again_never_reuses_a_nonce() {
        let (mut control, _events) = verified();
        let (response, _) = control.handle(&request("SETUP", Dictionary::new())).await;
        assert_eq!(response.status, 200);
        let phone = tokio::net::UdpSocket::bind((std::net::Ipv4Addr::LOCALHOST, 0))
            .await
            .unwrap();
        let mut mic = Dictionary::new();
        mic.insert("type".into(), int(stream_type::MAIN_AUDIO));
        mic.insert("streamConnectionID".into(), int(77));
        mic.insert("audioFormat".into(), int(1i64 << 30));
        mic.insert("audioType".into(), "speechRecognition".into());
        mic.insert("input".into(), true.into());
        mic.insert("dataPort".into(), int(phone.local_addr().unwrap().port()));
        let mut nonces = Vec::new();
        let mut packet = [0u8; 2048];
        // Set up, set up again, torn down and set up again.
        for teardown in [false, false, true] {
            if teardown {
                let (response, _) = control
                    .handle(&request("TEARDOWN", streams(mic.clone())))
                    .await;
                assert_eq!(response.status, 200);
            }
            let (response, _) = control
                .handle(&request("SETUP", streams(mic.clone())))
                .await;
            assert_eq!(response.status, 200);
            for _ in 0..2 {
                control
                    .on_command(SessionCommand::Microphone {
                        stream: StreamId(77),
                        payload: Bytes::from_static(b"opus"),
                        frames: 480,
                    })
                    .await;
                let len = tokio::time::timeout(Duration::from_secs(5), phone.recv(&mut packet))
                    .await
                    .expect("a packet")
                    .unwrap();
                let nonce: [u8; 8] = packet[len - 8..len].try_into().unwrap();
                nonces.push(u64::from_le_bytes(nonce));
            }
        }
        assert_eq!(nonces, [0, 1, 2, 3, 4, 5]);
        control.end_session();
    }

    /// A phone chooses its `streamConnectionID`s: the counters kept for microphone streams
    /// set up under ever new ones are bounded (they grew by one for each), and a stream set up
    /// again past the bound still never reuses a nonce.
    #[tokio::test]
    async fn the_microphone_counters_kept_are_bounded() {
        let (mut control, _events) = verified();
        let (response, _) = control.handle(&request("SETUP", Dictionary::new())).await;
        assert_eq!(response.status, 200);
        let phone = tokio::net::UdpSocket::bind((std::net::Ipv4Addr::LOCALHOST, 0))
            .await
            .unwrap();
        let mic = |id: usize| {
            let mut mic = Dictionary::new();
            mic.insert("type".into(), int(stream_type::MAIN_AUDIO));
            mic.insert("streamConnectionID".into(), int(i64::try_from(id).unwrap()));
            mic.insert("audioFormat".into(), int(1i64 << 30));
            mic.insert("audioType".into(), "speechRecognition".into());
            mic.insert("input".into(), true.into());
            mic.insert("dataPort".into(), int(phone.local_addr().unwrap().port()));
            streams(mic)
        };
        let mut packet = [0u8; 2048];
        let mut sent = std::collections::HashSet::new();
        let ids = (0..MAX_MIC_COUNTERS + 3).chain([MAX_MIC_COUNTERS + 1, 0]);
        for id in ids {
            let (response, _) = control.handle(&request("SETUP", mic(id))).await;
            assert_eq!(response.status, 200);
            for _ in 0..2 {
                control
                    .on_command(SessionCommand::Microphone {
                        stream: StreamId(u64::try_from(id).unwrap()),
                        payload: Bytes::from_static(b"opus"),
                        frames: 480,
                    })
                    .await;
                let len = tokio::time::timeout(Duration::from_secs(5), phone.recv(&mut packet))
                    .await
                    .expect("a packet")
                    .unwrap();
                let nonce: [u8; 8] = packet[len - 8..len].try_into().unwrap();
                assert!(
                    sent.insert((id, u64::from_le_bytes(nonce))),
                    "stream {id} reused nonce {}",
                    u64::from_le_bytes(nonce)
                );
            }
            let (response, _) = control.handle(&request("TEARDOWN", mic(id))).await;
            assert_eq!(response.status, 200);
            assert!(control.mic_counters.len() <= MAX_MIC_COUNTERS);
        }
        control.end_session();
    }

    /// A session SETUP that fails after taking the receiver's one session slot gives it
    /// back: with no session the watchdog is not armed, so a phone that left then would hold
    /// the slot for good.
    #[tokio::test]
    async fn a_failed_session_setup_gives_the_slot_back() {
        let (mut control, _events) = verified();
        // Not an address of this machine: no session socket can be bound next to it.
        control.local = SocketAddr::from(([192, 0, 2, 1], 7000));
        let (response, _) = control.handle(&request("SETUP", Dictionary::new())).await;
        assert_eq!(response.status, 500);
        assert!(control.session.is_none());
        assert_eq!(*control.ctx.active_session.lock().unwrap(), None);
    }

    /// `Receiver::with_silence_limit(Duration::MAX)` turns the watchdog off; it must not
    /// overflow (a panic in the connection's task would end the session).
    #[tokio::test]
    async fn a_silence_limit_too_long_to_multiply_does_not_overflow() {
        let (mut control, _events) = verified();
        control.silence_limit = Duration::MAX;
        assert_eq!(control.watchdog_limit(), None);
        let (response, _) = control.handle(&request("SETUP", Dictionary::new())).await;
        assert_eq!(response.status, 200);
        assert_eq!(control.watchdog_limit(), Some(Duration::MAX));
        control.end_session();
    }

    /// Each audio stream holds two sockets and a task until it is torn down: a session has at
    /// most [`MAX_STREAMS`], however many it sets up, and may replace one of them.
    #[tokio::test]
    async fn a_session_has_a_bounded_number_of_streams() {
        let (mut control, _events) = verified();
        let (response, _) = control.handle(&request("SETUP", Dictionary::new())).await;
        assert_eq!(response.status, 200);
        let audio = |id: i64| {
            let mut stream = Dictionary::new();
            stream.insert("type".into(), int(stream_type::MAIN_AUDIO));
            stream.insert("streamConnectionID".into(), int(id));
            stream.insert("audioFormat".into(), int(1i64 << 30));
            stream.insert("audioType".into(), "default".into());
            streams(stream)
        };
        for id in 0..MAX_STREAMS {
            let (response, _) = control
                .handle(&request("SETUP", audio(i64::try_from(id).unwrap())))
                .await;
            assert_eq!(response.status, 200, "stream {id}");
        }
        let (response, _) = control.handle(&request("SETUP", audio(-1))).await;
        assert_ne!(response.status, 200, "one stream too many");
        assert_eq!(control.streams.len(), MAX_STREAMS);
        // Set up again, a stream it has is replaced.
        let (response, _) = control.handle(&request("SETUP", audio(0))).await;
        assert_eq!(response.status, 200);
        assert_eq!(control.streams.len(), MAX_STREAMS);
        control.end_session();
    }

    #[tokio::test]
    async fn streams_set_up_and_torn_down_do_not_pile_up() {
        let (mut control, _events) = verified();
        let (response, _) = control.handle(&request("SETUP", Dictionary::new())).await;
        assert_eq!(response.status, 200);
        let mut prompt = Dictionary::new();
        prompt.insert("type".into(), int(stream_type::ALT_AUDIO));
        prompt.insert("streamConnectionID".into(), int(42));
        prompt.insert("audioFormat".into(), int(1i64 << 30));
        prompt.insert("audioType".into(), "default".into());
        for _ in 0..50 {
            let (response, _) = control
                .handle(&request("SETUP", streams(prompt.clone())))
                .await;
            assert_eq!(response.status, 200);
            let (response, _) = control
                .handle(&request("TEARDOWN", streams(prompt.clone())))
                .await;
            assert_eq!(response.status, 200);
            // Let the runtime finish the aborted task.
            tokio::task::yield_now().await;
        }
        assert!(control.streams.is_empty());
        assert!(
            control.stream_tasks.len() <= 2,
            "{} finished stream tasks kept",
            control.stream_tasks.len()
        );
        control.end_session();
    }

    /// Runs pair-setup on `control` as phone `id` with long-term key `key`, transient or
    /// not, doing what each reply asks: the TLV error of the last reply, if any.
    async fn pair_setup_as(
        control: &mut Control,
        id: &[u8],
        key: &ed25519_dalek::SigningKey,
        transient: bool,
    ) -> Option<u8> {
        use carplay_hap::client::PairSetupClient;
        use carplay_hap::method;
        use carplay_hap::tlv8::{Tlv8, TlvType};

        let post = |body: Bytes| {
            Request::new("POST", "/pair-setup", "RTSP/1.0").with_body(CONTENT_TYPE_TLV8, body)
        };
        let mut phone = PairSetupClient::new(
            AIRPLAY_SETUP_CODE,
            id,
            key.clone(),
            method::PAIR_SETUP,
            transient,
            &mut OsRng,
        );
        let (m2, _) = control.handle(&post(phone.m1())).await;
        let m3 = phone.m3(&m2.body).unwrap();
        let (m4, after) = control.handle(&post(m3)).await;
        assert!(control.after_response(after).is_none());
        let (_, m5) = phone.m5(&m4.body).unwrap();
        let last = match m5 {
            Some(m5) => {
                let (m6, after) = control.handle(&post(m5)).await;
                assert!(control.after_response(after).is_none());
                m6
            }
            None => m4,
        };
        assert_eq!(last.status, 200);
        Tlv8::decode(&last.body).unwrap().get_u8(TlvType::Error)
    }

    /// The SETUP of a session with a microphone stream.
    fn session_with_microphone() -> Dictionary {
        let mut mic = Dictionary::new();
        mic.insert("type".into(), int(stream_type::MAIN_AUDIO));
        mic.insert("streamConnectionID".into(), int(77));
        mic.insert("audioFormat".into(), int(1i64 << 30));
        mic.insert("audioType".into(), "telephony".into());
        mic.insert("input".into(), true.into());
        mic.insert("dataPort".into(), int(9));
        streams(mic)
    }

    /// Anyone may pair transiently with the fixed setup code: that encrypts the connection,
    /// but it sets up no session and no stream (the car's microphone included), and the
    /// application hears nothing of it. A real iPhone pair-verifies against its stored
    /// pairing; the same connection may then set up a session.
    #[tokio::test]
    async fn a_transient_pairing_sets_up_nothing() {
        let (mut control, mut events) = verified();
        control.shared = None;
        control.verified_controller = None;
        let stranger = ed25519_dalek::SigningKey::from_bytes(&[9; 32]);
        assert_eq!(
            pair_setup_as(&mut control, b"stranger", &stranger, true).await,
            None
        );
        assert!(control.shared.is_some(), "encrypted");
        for body in [Dictionary::new(), session_with_microphone()] {
            let (response, after) = control.handle(&request("SETUP", body)).await;
            assert_eq!(response.status, 470);
            assert!(control.after_response(after).is_none());
        }
        assert!(control.session.is_none() && control.streams.is_empty());
        let command = Request::new("POST", "/command", "RTSP/1.0");
        assert_eq!(control.handle(&command).await.0.status, 455);
        let heard: Vec<_> = std::iter::from_fn(|| events.try_recv().ok()).collect();
        assert!(heard.is_empty(), "{heard:?}");

        // Pair-verify against the stored pairing, on the same connection.
        control.after_response(After::Encrypt {
            shared: Zeroizing::new(vec![2; 32]),
            controller: Some(PHONE.to_vec()),
        });
        let (response, _) = control
            .handle(&request("SETUP", session_with_microphone()))
            .await;
        assert_eq!(response.status, 200);
        assert!(control.streams.values().any(|s| s.mic.is_some()));
        let heard: Vec<_> = std::iter::from_fn(|| events.try_recv().ok()).collect();
        assert!(
            matches!(&heard[0], SessionEvent::Verified { controller, .. } if controller == "phone")
        );
        assert!(heard.iter().any(
            |e| matches!(e, SessionEvent::AudioStarted { stream, .. } if stream.wants_microphone)
        ));
        control.end_session();
    }

    /// The keys a SETUP is answered with are the connection's last: after a transient
    /// pair-setup they are that pairing's, though the connection pair-verified before it.
    #[tokio::test]
    async fn a_transient_pairing_after_pair_verify_sets_up_nothing() {
        let (mut control, _events) = verified();
        let stranger = ed25519_dalek::SigningKey::from_bytes(&[9; 32]);
        assert_eq!(
            pair_setup_as(&mut control, b"stranger", &stranger, true).await,
            None
        );
        let (response, _) = control.handle(&request("SETUP", Dictionary::new())).await;
        assert_eq!(response.status, 470);
    }

    /// A phone forgotten while it holds a verified connection sets up no session on it.
    #[tokio::test]
    async fn a_forgotten_pairing_sets_up_nothing() {
        let (mut control, _events) = verified();
        control.ctx.store.remove(PHONE).unwrap();
        let (response, _) = control.handle(&request("SETUP", Dictionary::new())).await;
        assert_eq!(response.status, 470);
        assert!(control.session.is_none());
    }

    /// A phone that has not paired before is stored only while the pairing window is open:
    /// outside it, its M5 is answered Unavailable (6), one line at warn through the limit,
    /// and nothing is stored.
    #[tokio::test]
    async fn a_new_phone_pairs_only_while_pairing_is_open() {
        let (mut control, _events) = verified();
        control.shared = None;
        let new = ed25519_dalek::SigningKey::from_bytes(&[5; 32]);
        let (error, lines) = loud_lines(pair_setup_as(&mut control, b"new", &new, false)).await;
        assert_eq!(error, Some(6));
        assert_eq!(
            lines,
            [(tracing::Level::WARN, "pair-setup failed".to_owned())]
        );
        assert!(control.ctx.store.get(b"new").is_none());
        assert_eq!(control.ctx.sessionless.log.held_back(), [0; 5]);

        control.ctx.pairing.set_open(true);
        assert_eq!(pair_setup_as(&mut control, b"new", &new, false).await, None);
        assert!(control.ctx.store.get(b"new").is_some());
    }

    /// The real iPhone runs a full pair-setup on every connection: a stored one pairs again
    /// while the window is closed. Whether it presented the key stored for it is logged at
    /// info once per phone, by fingerprint, never the key.
    #[tokio::test]
    async fn a_stored_phone_pairing_again_is_logged_once() {
        let (mut control, _events) = verified();
        control.shared = None;
        let key = ed25519_dalek::SigningKey::from_bytes(&[3; 32]);
        let other = ed25519_dalek::SigningKey::from_bytes(&[4; 32]);
        let ((), lines) = loud_lines(async {
            for key in [&key, &key, &other, &key] {
                assert_eq!(pair_setup_as(&mut control, PHONE, key, false).await, None);
            }
        })
        .await;
        assert_eq!(
            lines,
            [(
                tracing::Level::INFO,
                "a paired phone paired again with the long-term key stored for it (logged once \
                 per phone)"
                    .to_owned()
            )]
        );
        // Another phone, stored with another key than it presents.
        control
            .ctx
            .store
            .put(ControllerPairing {
                id: b"second".to_vec(),
                public_key: other.verifying_key().to_bytes(),
                admin: true,
            })
            .unwrap();
        let (error, lines) = loud_lines(pair_setup_as(&mut control, b"second", &key, false)).await;
        assert_eq!(error, None);
        assert_eq!(lines.len(), 1);
        assert!(lines[0].1.contains("another long-term key"), "{lines:?}");
        assert_eq!(
            control.ctx.store.get(b"second").unwrap().public_key,
            key.verifying_key().to_bytes()
        );
    }
}
