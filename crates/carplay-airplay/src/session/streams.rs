//! Per-stream tasks: screen (TCP), audio (UDP RTP), microphone uplink, timing and keep-alive.

use std::net::SocketAddr;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use bytes::{Bytes, BytesMut};
use carplay_hap::channel::Decryptor;
use tokio::io::AsyncReadExt;
use tokio::net::{TcpListener, UdpSocket};
use tokio::sync::mpsc;
use tracing::{debug, info, warn};
use zeroize::Zeroizing;

use super::control::ACCEPT_TIMEOUT;
use super::liveness::Liveness;
use super::{SessionCommand, SessionEvent, SessionId, StreamId};
use crate::data_message::Deframer;
use crate::rtp::{RtpDecryptor, RtpEncryptor};
use crate::screen::{ScreenDecoder, ScreenError, ScreenMessage};
use crate::server::Context;
use crate::timing::{ClockSync, NtpTime, TYPE_REQUEST, TYPE_RESPONSE, TimingPacket};

/// Receives the screen stream. A configuration the phone sends again unchanged is passed
/// over (decoders would start over and drop everything up to the next key frame, which the
/// phone sends only when asked); a changed one after frames have come asks the phone for
/// a key frame through `commands`, so a new decoder has something to start from.
pub(crate) async fn run_screen(
    listener: TcpListener,
    key: [u8; 32],
    id: SessionId,
    ctx: Arc<Context>,
    commands: mpsc::UnboundedSender<SessionCommand>,
    liveness: Liveness,
) {
    let mut stream = match tokio::time::timeout(ACCEPT_TIMEOUT, listener.accept()).await {
        Ok(Ok((stream, peer))) => {
            info!(session = id.0, %peer, "screen stream connected");
            stream
        }
        Ok(Err(err)) => {
            warn!(session = id.0, %err, "screen accept failed");
            return;
        }
        Err(_) => {
            warn!(session = id.0, "phone never connected to the screen stream");
            return;
        }
    };
    drop(listener);
    let mut decoder = ScreenDecoder::new(Some(key));
    let mut frames: u64 = 0;
    let mut config: Option<(crate::screen::Codec, Bytes)> = None;
    loop {
        let buffer = decoder.receive_buffer();
        // `read_buf` reads no more than the room left.
        buffer.reserve(64 * 1024);
        match stream.read_buf(buffer).await {
            Ok(0) => break,
            Ok(_) => liveness.heard(),
            Err(err) => {
                debug!(session = id.0, %err, "screen stream read error");
                break;
            }
        }
        loop {
            match decoder.next_message() {
                Ok(Some(ScreenMessage::Config { codec, record, .. })) => {
                    if config.as_ref() == Some(&(codec, record.clone())) {
                        debug!(session = id.0, "the same video configuration again; kept");
                        continue;
                    }
                    info!(session = id.0, ?codec, "video configuration received");
                    config = Some((codec, record.clone()));
                    ctx.emit(SessionEvent::VideoConfig {
                        session: id,
                        codec,
                        record,
                    });
                    if frames > 0 {
                        // The decoders start over with it: they need a key frame.
                        let _ = commands.send(SessionCommand::ForceKeyFrame);
                    }
                }
                Ok(Some(ScreenMessage::Frame { data, timestamp })) => {
                    frames += 1;
                    if frames == 1 {
                        info!(session = id.0, "first video frame received");
                    }
                    ctx.emit(SessionEvent::VideoFrame {
                        session: id,
                        data,
                        timestamp,
                    });
                }
                Ok(Some(ScreenMessage::Paused { flags })) => {
                    info!(session = id.0, flags, "phone paused the video");
                }
                Ok(Some(ScreenMessage::Other { opcode })) => {
                    debug!(session = id.0, opcode, "screen message ignored");
                }
                Ok(Some(ScreenMessage::KeepAlive)) => {}
                Ok(None) => break,
                Err(err @ ScreenError::BadConfig { .. }) => {
                    // Consumed; a later configuration may still work.
                    warn!(session = id.0, %err, "screen stream: configuration ignored");
                }
                Err(err) => {
                    warn!(session = id.0, %err, "screen stream error");
                    ctx.emit(SessionEvent::VideoStopped { session: id });
                    return;
                }
            }
        }
    }
    debug!(session = id.0, frames, "screen stream ended");
    ctx.emit(SessionEvent::VideoStopped { session: id });
}

pub(crate) async fn run_audio(
    data: Arc<UdpSocket>,
    control: UdpSocket,
    key: [u8; 32],
    id: SessionId,
    stream: StreamId,
    ctx: Arc<Context>,
    liveness: Liveness,
) {
    let decryptor = RtpDecryptor::new(key);
    let mut packet = vec![0u8; 64 * 1024];
    let mut control_packet = vec![0u8; 2048];
    let mut failures: u64 = 0;
    let mut control_packets: u64 = 0;
    loop {
        tokio::select! {
            received = data.recv_from(&mut packet) => {
                let Ok((len, _)) = received else { return };
                match decryptor.decrypt(&packet[..len]) {
                    Ok(rtp) => {
                        liveness.heard();
                        ctx.emit(SessionEvent::Audio {
                            session: id,
                            stream,
                            timestamp: rtp.timestamp,
                            payload: Bytes::from(rtp.payload),
                        });
                    }
                    Err(err) => {
                        failures += 1;
                        if failures.is_power_of_two() {
                            debug!(session = id.0, ?stream, %err, failures, "dropping audio packet");
                        }
                    }
                }
            }
            // RTCP from the phone: nothing acts on it yet. What it holds (sync packets
            // tying RTP time to the phone's clock?) is logged to find out.
            received = control.recv_from(&mut control_packet) => {
                let Ok((len, _)) = received else { return };
                control_packets += 1;
                if control_packets <= 8 || control_packets.is_power_of_two() {
                    let head = control_packet[..len.min(48)].iter().fold(
                        String::new(),
                        |mut head, byte| {
                            use std::fmt::Write as _;
                            let _ = write!(head, "{byte:02x}");
                            head
                        },
                    );
                    debug!(
                        session = id.0,
                        ?stream,
                        count = control_packets,
                        len,
                        head,
                        "audio control packet"
                    );
                }
            }
        }
    }
}

/// Sends microphone audio to the phone.
pub(crate) struct MicSender {
    socket: Arc<UdpSocket>,
    destination: SocketAddr,
    encryptor: RtpEncryptor,
    timestamp: u32,
}

impl MicSender {
    /// A sender whose first packet takes nonce counter `counter`: a key is never to seal two
    /// packets under one nonce, and a stream set up again has the key it had.
    pub(crate) fn new(
        socket: Arc<UdpSocket>,
        destination: SocketAddr,
        key: [u8; 32],
        stream_type: i64,
        counter: u64,
    ) -> Self {
        let mut seed = [0u8; 6];
        rand_core::RngCore::fill_bytes(&mut rand_core::OsRng, &mut seed);
        let ssrc = u32::from_le_bytes([seed[0], seed[1], seed[2], seed[3]]);
        let sequence = u16::from_le_bytes([seed[4], seed[5]]);
        Self {
            socket,
            destination,
            encryptor: RtpEncryptor::new(
                key,
                u8::try_from(stream_type).unwrap_or(100),
                ssrc,
                sequence,
            )
            .with_counter(counter),
            timestamp: 0,
        }
    }

    /// The nonce counter the next packet takes.
    pub(crate) fn next_counter(&self) -> u64 {
        self.encryptor.counter()
    }

    /// Moves the RTP timestamp on by `frames` without sending: audio that was lost here.
    pub(crate) fn skip(&mut self, frames: u32) {
        self.timestamp = self.timestamp.wrapping_add(frames);
    }

    pub(crate) async fn send(&mut self, payload: &[u8], frames: u32) -> std::io::Result<()> {
        let packet = self.encryptor.seal(self.timestamp, payload);
        self.timestamp = self.timestamp.wrapping_add(frames);
        self.socket
            .send_to(&packet, self.destination)
            .await
            .map(|_| ())
    }
}

pub(crate) async fn run_timing(
    socket: UdpSocket,
    phone: Option<SocketAddr>,
    clock: Arc<Mutex<ClockSync>>,
) {
    let mut buffer = [0u8; 128];
    let mut sent: u32 = 0;
    let mut next = tokio::time::Instant::now();
    loop {
        tokio::select! {
            () = tokio::time::sleep_until(next), if phone.is_some() => {
                if let Some(phone) = phone {
                    let request = TimingPacket::request(NtpTime::now());
                    let _ = socket.send_to(&request.encode(), phone).await;
                }
                sent += 1;
                // A quick burst to converge, then once a second.
                let gap = if sent < 5 { Duration::from_millis(50) } else { Duration::from_secs(1) };
                next = tokio::time::Instant::now() + gap;
            }
            received = socket.recv_from(&mut buffer) => {
                let Ok((len, from)) = received else { return };
                let now = NtpTime::now();
                let Some(packet) = TimingPacket::decode(&buffer[..len]) else { continue };
                match packet.kind {
                    TYPE_REQUEST => {
                        let reply = packet.respond(now, NtpTime::now());
                        let _ = socket.send_to(&reply.encode(), from).await;
                    }
                    TYPE_RESPONSE => {
                        if let Ok(mut clock) = clock.lock() {
                            clock.add_response(&packet, now);
                        }
                    }
                    _ => {}
                }
            }
        }
    }
}

pub(crate) async fn run_keep_alive(socket: UdpSocket) {
    let mut buffer = [0u8; 64];
    while socket.recv_from(&mut buffer).await.is_ok() {}
}

pub(crate) async fn run_drain(listener: TcpListener) {
    let Ok(Ok((mut stream, _))) = tokio::time::timeout(ACCEPT_TIMEOUT, listener.accept()).await
    else {
        return;
    };
    let mut buffer = vec![0u8; 16 * 1024];
    while matches!(stream.read(&mut buffer).await, Ok(n) if n > 0) {}
}

/// The iAP2 tunnel (data stream type 130), which carries the phone's iAP2 packets to the
/// receiver in [data messages](crate::data_message) (or bare) inside encrypted frames; they become
/// [`SessionEvent::Iap2Data`]. The receiver's packets go the other way as `iAPSendMessage`
/// commands: an iPhone on iOS 27 ignores anything written to this stream.
pub(crate) async fn run_iap2_tunnel(
    listener: TcpListener,
    key: Zeroizing<[u8; 32]>,
    id: SessionId,
    ctx: Arc<Context>,
) {
    let stream = match tokio::time::timeout(ACCEPT_TIMEOUT, listener.accept()).await {
        Ok(Ok((stream, peer))) => {
            info!(session = id.0, %peer, "iAP2 tunnel connected");
            stream
        }
        Ok(Err(err)) => {
            warn!(session = id.0, %err, "iAP2 tunnel accept failed");
            return;
        }
        Err(_) => {
            warn!(session = id.0, "phone never connected to the iAP2 tunnel");
            return;
        }
    };
    drop(listener);
    let mut decryptor = Decryptor::with_max_block_len(*key, usize::from(u16::MAX));
    let mut deframer = Deframer::new();
    // Kept open (not shut down) for as long as the phone keeps its end open.
    let (mut reader, _writer) = stream.into_split();
    let mut buffer = BytesMut::with_capacity(16 * 1024);
    ctx.emit(SessionEvent::Iap2TunnelOpened { session: id });
    loop {
        match reader.read_buf(&mut buffer).await {
            Ok(0) => break,
            Ok(_) => {}
            Err(err) => {
                debug!(session = id.0, %err, "iAP2 tunnel read error");
                break;
            }
        }
        decryptor.extend(&buffer.split());
        let Ok(plain) = decryptor.decrypt_available() else {
            warn!(session = id.0, block_len = ?decryptor.next_block_len(), "iAP2 tunnel failed authentication");
            break;
        };
        let first = deframer.framing().is_none();
        let messages = match deframer.push(&plain) {
            Ok(messages) => messages,
            Err(err) => {
                warn!(session = id.0, %err, "iAP2 tunnel unreadable");
                break;
            }
        };
        if first && let Some(framing) = deframer.framing() {
            info!(session = id.0, ?framing, "iAP2 tunnel framing");
        }
        for message in messages {
            if !message.kind.is_empty() && message.kind != "asyn" {
                debug!(
                    session = id.0,
                    kind = message.kind,
                    "iAP2 tunnel message of another kind"
                );
            }
            ctx.emit(SessionEvent::Iap2Data {
                session: id,
                data: message.payload,
            });
        }
    }
    debug!(session = id.0, "iAP2 tunnel closed");
    ctx.emit(SessionEvent::Iap2TunnelClosed { session: id });
}

#[cfg(test)]
mod tests {
    use std::time::Instant;

    use carplay_hap::{AccessoryIdentity, MemoryPairingStore};
    use tokio::io::AsyncWriteExt as _;
    use tokio::net::TcpStream;

    use super::*;
    use crate::playback::PlaybackClock;
    use crate::screen::{HEADER_LEN, ScreenEncoder};

    const KEY: [u8; 32] = [9; 32];
    const AVCC: &[u8] = &[
        1, 0x64, 0, 0x1F, 0xFF, 0xE1, 0, 4, 0x67, 0x64, 0, 0x1F, 1, 0, 4, 0x68, 0xEE, 0x3C, 0x80,
    ];

    /// A screen stream task, and the phone's end of its connection.
    async fn screen() -> (
        TcpStream,
        mpsc::UnboundedReceiver<SessionEvent>,
        tokio::task::JoinHandle<()>,
    ) {
        let (events, events_rx) = mpsc::unbounded_channel();
        let ctx = Arc::new(Context {
            info: crate::info::tests::sample(),
            identity: Arc::new(AccessoryIdentity::new("ID", [7u8; 32])),
            store: Arc::new(MemoryPairingStore::new()),
            coprocessor: Arc::new(carplay_mfi::testing::coprocessor()),
            pairing: crate::PairingWindow::default(),
            pairing_again_logged: Mutex::default(),
            events,
            active_session: Mutex::new(None),
            sessionless: Arc::default(),
            playback: Arc::new(PlaybackClock::default()),
            started: Instant::now(),
        });
        let listener = TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, 0))
            .await
            .unwrap();
        let address = listener.local_addr().unwrap();
        let (commands, _) = mpsc::unbounded_channel();
        let task = tokio::spawn(run_screen(
            listener,
            KEY,
            SessionId(1),
            ctx,
            commands,
            Liveness::new(Instant::now()),
        ));
        (TcpStream::connect(address).await.unwrap(), events_rx, task)
    }

    async fn next(events: &mut mpsc::UnboundedReceiver<SessionEvent>) -> SessionEvent {
        tokio::time::timeout(Duration::from_secs(5), events.recv())
            .await
            .expect("an event")
            .expect("open channel")
    }

    /// A frame several reads long, frames split across reads, then one that fails
    /// authentication, which ends the stream.
    #[tokio::test]
    async fn frames_of_any_size_in_any_reads_then_a_bad_one_ends_the_stream() {
        let (mut phone, mut events, task) = screen().await;
        let mut encoder = ScreenEncoder::new(Some(KEY));
        let large: Vec<u8> = (0..300_000u32).map(|i| i.to_le_bytes()[0]).collect();
        let mut wire = encoder.config(AVCC, 800.0, 480.0);
        wire.extend(encoder.frame(&large, 1));
        wire.extend(encoder.keep_alive());
        wire.extend(encoder.frame(&[0, 0, 0, 1, 0x41], 2));
        for chunk in wire.chunks(7_919) {
            phone.write_all(chunk).await.unwrap();
        }
        assert!(
            matches!(next(&mut events).await, SessionEvent::VideoConfig { record, .. } if record == AVCC)
        );
        assert!(
            matches!(next(&mut events).await, SessionEvent::VideoFrame { data, timestamp: 1, .. } if data == large)
        );
        assert!(
            matches!(next(&mut events).await, SessionEvent::VideoFrame { data, timestamp: 2, .. } if data.as_ref() == [0, 0, 0, 1, 0x41])
        );
        let mut bad = encoder.frame(&[0, 0, 0, 1, 0x41], 3);
        bad[HEADER_LEN] ^= 1;
        phone.write_all(&bad).await.unwrap();
        assert!(matches!(
            next(&mut events).await,
            SessionEvent::VideoStopped { .. }
        ));
        tokio::time::timeout(Duration::from_secs(5), task)
            .await
            .expect("the stream ends")
            .unwrap();
    }

    /// A phone that closes the stream partway through a frame: what came of it is dropped.
    #[tokio::test]
    async fn a_stream_closed_mid_frame_ends_without_it() {
        let (mut phone, mut events, task) = screen().await;
        let mut encoder = ScreenEncoder::new(Some(KEY));
        let mut wire = encoder.config(AVCC, 800.0, 480.0);
        let frame = encoder.frame(&vec![0xA5; 100_000], 1);
        wire.extend(&frame[..frame.len() / 2]);
        phone.write_all(&wire).await.unwrap();
        drop(phone);
        assert!(matches!(
            next(&mut events).await,
            SessionEvent::VideoConfig { .. }
        ));
        assert!(matches!(
            next(&mut events).await,
            SessionEvent::VideoStopped { .. }
        ));
        tokio::time::timeout(Duration::from_secs(5), task)
            .await
            .expect("the stream ends")
            .unwrap();
    }
}
