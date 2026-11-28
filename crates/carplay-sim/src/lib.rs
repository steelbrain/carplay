//! A simulated iPhone: the AirPlay sender side of a CarPlay session, speaking the same wire
//! protocol a phone does, so the receiver can be tested end to end without hardware.
//!
//! [`ControlClient`] drives the control connection (pairing, `/auth-setup`, SETUP, RECORD,
//! commands); [`EventClient`], [`ScreenSender`] and [`AudioSender`] cover the event channel
//! and the media streams.

use std::net::SocketAddr;

use bytes::{Bytes, BytesMut};
use carplay_airplay::rtp::RtpEncryptor;
use carplay_airplay::rtsp::{
    self, CONTENT_TYPE_OCTETS, CONTENT_TYPE_PLIST, CONTENT_TYPE_TLV8, Request, Response,
};
use carplay_airplay::screen::ScreenEncoder;
use carplay_airplay::timing::{NtpTime, TYPE_REQUEST, TimingPacket};
use carplay_hap::channel::{Decryptor, Encryptor};
use carplay_hap::client::{PairSetupClient, PairVerifyClient, PairedAccessory};
use carplay_hap::mfi_sap::{AuthSetupClient, AuthSetupProof};
use carplay_hap::{AIRPLAY_SETUP_CODE, keys, method};
use ed25519_dalek::SigningKey;
use plist::{Dictionary, Value};
use rand_core::{OsRng, RngCore};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpStream, UdpSocket};
use zeroize::Zeroizing;

/// `clientTypeUUID` of the iAP2 tunnel data stream.
pub const IAP2_TUNNEL_CLIENT_TYPE: &str = "E9459FD0-BCAD-4C45-820F-1E72447EF2F2";

/// Errors talking to the receiver.
#[derive(Debug, thiserror::Error)]
pub enum SimError {
    /// Socket error.
    #[error("I/O: {0}")]
    Io(#[from] std::io::Error),
    /// The receiver sent something malformed.
    #[error("protocol: {0}")]
    Protocol(String),
    /// The receiver answered with a non-200 status.
    #[error("{method} {path} returned {status}")]
    Status {
        /// Request method.
        method: String,
        /// Request path.
        path: String,
        /// Status code.
        status: u16,
    },
}

fn protocol(message: impl Into<String>) -> SimError {
    SimError::Protocol(message.into())
}

/// The phone's long-term pairing identity.
#[derive(Debug, Clone)]
pub struct PhoneIdentity {
    /// Pairing identifier (a UUID string on real phones).
    pub id: String,
    /// Long-term Ed25519 key.
    pub key: SigningKey,
    /// The phone's Bluetooth MAC, sent as `deviceID`.
    pub bluetooth_id: String,
}

impl PhoneIdentity {
    /// A fresh random identity.
    pub fn generate() -> Self {
        let mut bytes = [0u8; 22];
        OsRng.fill_bytes(&mut bytes);
        let hex = |range: std::ops::Range<usize>| -> String {
            use std::fmt::Write as _;
            bytes[range].iter().fold(String::new(), |mut out, b| {
                let _ = write!(out, "{b:02X}");
                out
            })
        };
        let id = format!(
            "{}-{}-{}-{}-{}",
            hex(0..4),
            hex(4..6),
            hex(6..8),
            hex(8..10),
            hex(10..16)
        );
        // A locally administered unicast MAC.
        let mut mac = [0u8; 6];
        mac.copy_from_slice(&bytes[16..22]);
        mac[0] = (mac[0] & 0xFC) | 0x02;
        let bluetooth_id = mac
            .iter()
            .map(|b| format!("{b:02X}"))
            .collect::<Vec<_>>()
            .join(":");
        Self {
            id,
            key: SigningKey::generate(&mut OsRng),
            bluetooth_id,
        }
    }
}

/// Ports the receiver returned from the session SETUP.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SessionPorts {
    /// Event channel (TCP).
    pub event: u16,
    /// Timing (UDP).
    pub timing: u16,
    /// Keep-alive (UDP).
    pub keep_alive: Option<u16>,
    /// Controller features the receiver enabled.
    pub enabled_features: Vec<String>,
}

/// The control connection, from the phone's side.
#[derive(Debug)]
pub struct ControlClient {
    stream: TcpStream,
    decoder: rtsp::Decoder,
    encryptor: Option<Encryptor>,
    decryptor: Option<Decryptor>,
    cseq: u64,
    shared: Option<Zeroizing<[u8; 32]>>,
    target: SocketAddr,
}

impl ControlClient {
    /// Connects to the receiver's control port.
    pub async fn connect(target: SocketAddr) -> Result<Self, SimError> {
        let stream = TcpStream::connect(target).await?;
        stream.set_nodelay(true)?;
        Ok(Self {
            stream,
            decoder: rtsp::Decoder::new(),
            encryptor: None,
            decryptor: None,
            cseq: 0,
            shared: None,
            target,
        })
    }

    /// The pair-verify shared secret, once verified.
    pub fn shared_secret(&self) -> Option<&[u8; 32]> {
        self.shared.as_deref()
    }

    /// Sends a request and waits for its response.
    pub async fn request(&mut self, mut request: Request) -> Result<Response, SimError> {
        request.headers.set("CSeq", self.cseq.to_string());
        request.headers.set("User-Agent", "AirPlay/950.7.1");
        self.cseq += 1;
        let bytes = request.encode();
        match &mut self.encryptor {
            Some(encryptor) => self.stream.write_all(&encryptor.encrypt(&bytes)).await?,
            None => self.stream.write_all(&bytes).await?,
        }
        let mut buffer = BytesMut::with_capacity(8192);
        loop {
            match self.decoder.next_message() {
                Ok(Some(rtsp::Message::Response(response))) => return Ok(response),
                Ok(Some(rtsp::Message::Request(_))) => return Err(protocol("request on control")),
                Ok(None) => {}
                Err(err) => return Err(protocol(err.to_string())),
            }
            if self.stream.read_buf(&mut buffer).await? == 0 {
                return Err(protocol("receiver closed the control connection"));
            }
            let data = buffer.split();
            match &mut self.decryptor {
                Some(decryptor) => {
                    decryptor.extend(&data);
                    let plaintext = decryptor
                        .decrypt_available()
                        .map_err(|_| protocol("control decrypt failed"))?;
                    self.decoder.extend(&plaintext);
                }
                None => self.decoder.extend(&data),
            }
        }
    }

    async fn expect_ok(&mut self, request: Request) -> Result<Response, SimError> {
        let (method, path) = (request.method.clone(), request.path().to_owned());
        let response = self.request(request).await?;
        if response.status == 200 {
            Ok(response)
        } else {
            Err(SimError::Status {
                method,
                path,
                status: response.status,
            })
        }
    }

    async fn post_tlv(&mut self, path: &str, body: Bytes, hkp: &str) -> Result<Bytes, SimError> {
        let mut request = Request::new("POST", path, "RTSP/1.0").with_body(CONTENT_TYPE_TLV8, body);
        request.headers.set("X-Apple-HKP", hkp);
        Ok(self.expect_ok(request).await?.body)
    }

    /// Runs pair-setup (method 0, PIN 3939) and returns the receiver's long-term identity.
    pub async fn pair_setup(&mut self, phone: &PhoneIdentity) -> Result<PairedAccessory, SimError> {
        let mut client = PairSetupClient::new(
            AIRPLAY_SETUP_CODE,
            phone.id.as_bytes(),
            phone.key.clone(),
            method::PAIR_SETUP,
            false,
            &mut OsRng,
        );
        let m2 = self.post_tlv("/pair-setup", client.m1(), "0").await?;
        let m3 = client.m3(&m2).map_err(|e| protocol(e.to_string()))?;
        let m4 = self.post_tlv("/pair-setup", m3, "0").await?;
        let (_, m5) = client.m5(&m4).map_err(|e| protocol(e.to_string()))?;
        let m5 = m5.ok_or_else(|| protocol("no M5 for a full pairing"))?;
        let m6 = self.post_tlv("/pair-setup", m5, "0").await?;
        client.finish(&m6).map_err(|e| protocol(e.to_string()))
    }

    /// Runs a transient pair-setup (M1 to M4, nothing stored), as AirPlay senders may and an
    /// iPhone starting CarPlay does not, and switches the connection to encryption with the
    /// SRP session key. Anyone may: the setup code is fixed.
    pub async fn pair_setup_transient(&mut self) -> Result<(), SimError> {
        let mut client = PairSetupClient::new(
            AIRPLAY_SETUP_CODE,
            b"transient".to_vec(),
            SigningKey::generate(&mut OsRng),
            method::PAIR_SETUP,
            true,
            &mut OsRng,
        );
        let m2 = self.post_tlv("/pair-setup", client.m1(), "4").await?;
        let m3 = client.m3(&m2).map_err(|e| protocol(e.to_string()))?;
        let m4 = self.post_tlv("/pair-setup", m3, "4").await?;
        client.m5(&m4).map_err(|e| protocol(e.to_string()))?;
        let key = client
            .session_key()
            .ok_or_else(|| protocol("no SRP session key"))?;
        let control = keys::control(key);
        self.encryptor = Some(Encryptor::new(*control.decrypt));
        self.decryptor = Some(Decryptor::new(*control.encrypt));
        Ok(())
    }

    /// Runs pair-verify and switches the connection to encryption.
    pub async fn pair_verify(
        &mut self,
        phone: &PhoneIdentity,
        accessory_public_key: [u8; 32],
    ) -> Result<(), SimError> {
        let mut client = PairVerifyClient::new(
            phone.id.as_bytes(),
            phone.key.clone(),
            accessory_public_key,
            &mut OsRng,
        );
        let m2 = self.post_tlv("/pair-verify", client.m1(), "2").await?;
        let m3 = client.m3(&m2).map_err(|e| protocol(e.to_string()))?;
        let m4 = self.post_tlv("/pair-verify", m3, "2").await?;
        let shared = client.finish(&m4).map_err(|e| protocol(e.to_string()))?;
        // The phone's write key is the receiver's decrypt key, and vice versa.
        let control = keys::control(shared.as_ref());
        self.encryptor = Some(Encryptor::new(*control.decrypt));
        self.decryptor = Some(Decryptor::new(*control.encrypt));
        self.shared = Some(shared);
        Ok(())
    }

    /// Runs `/auth-setup` and returns the receiver's decrypted MFi proof.
    pub async fn auth_setup(&mut self) -> Result<AuthSetupProof, SimError> {
        let client = AuthSetupClient::new(&mut OsRng);
        let request = Request::new("POST", "/auth-setup", "RTSP/1.0")
            .with_body(CONTENT_TYPE_OCTETS, client.request());
        let response = self.expect_ok(request).await?;
        client
            .read_response(&response.body)
            .map_err(|e| protocol(e.to_string()))
    }

    /// Session-level SETUP.
    pub async fn setup_session(
        &mut self,
        phone: &PhoneIdentity,
        timing_port: u16,
        features: &[&str],
    ) -> Result<SessionPorts, SimError> {
        let mut body = Dictionary::new();
        body.insert("deviceID".into(), phone.bluetooth_id.clone().into());
        body.insert("name".into(), "Simulated iPhone".into());
        body.insert("model".into(), "iPhone17,1".into());
        body.insert("osVersion".into(), "26.1".into());
        body.insert("sourceVersion".into(), "950.7.1".into());
        body.insert(
            "timingPort".into(),
            Value::Integer(i64::from(timing_port).into()),
        );
        body.insert("keepAliveLowPower".into(), true.into());
        body.insert(
            "features".into(),
            Value::Array(
                features
                    .iter()
                    .map(|f| Value::String((*f).into()))
                    .collect(),
            ),
        );
        let response = self.setup(body).await?;
        let port = |key: &str| {
            response
                .get(key)
                .and_then(Value::as_signed_integer)
                .and_then(|p| u16::try_from(p).ok())
        };
        Ok(SessionPorts {
            event: port("eventPort").ok_or_else(|| protocol("no eventPort"))?,
            timing: port("timingPort").ok_or_else(|| protocol("no timingPort"))?,
            keep_alive: port("keepAlivePort"),
            enabled_features: response
                .get("enabledFeatures")
                .and_then(Value::as_array)
                .map(|a| {
                    a.iter()
                        .filter_map(Value::as_string)
                        .map(str::to_owned)
                        .collect()
                })
                .unwrap_or_default(),
        })
    }

    async fn setup(&mut self, body: Dictionary) -> Result<Dictionary, SimError> {
        let uri = format!("rtsp://{}/{}", self.target, 1_234_567);
        let request = Request::new("SETUP", &uri, "RTSP/1.0")
            .with_body(CONTENT_TYPE_PLIST, plist_bytes(body));
        let response = self.expect_ok(request).await?;
        plist::from_bytes::<Value>(&response.body)
            .ok()
            .and_then(Value::into_dictionary)
            .ok_or_else(|| protocol("SETUP response is not a dictionary"))
    }

    /// Stream-level SETUP of the main screen; returns the data port.
    pub async fn setup_screen(
        &mut self,
        stream_connection_id: i64,
        display_uuid: &str,
    ) -> Result<u16, SimError> {
        let mut stream = Dictionary::new();
        stream.insert("type".into(), Value::Integer(110.into()));
        stream.insert(
            "streamConnectionID".into(),
            Value::Integer(stream_connection_id.into()),
        );
        stream.insert("uuid".into(), display_uuid.into());
        stream.insert("latencyMs".into(), Value::Integer(75.into()));
        let response = self.setup_streams(vec![stream]).await?;
        stream_port(&response, "dataPort")
    }

    /// Stream-level SETUP of an audio stream; returns `(dataPort, controlPort)`. Like the
    /// phone, which tears the stream down otherwise, it does not accept a reply that does not
    /// echo the `streamConnectionID`.
    pub async fn setup_audio(
        &mut self,
        stream_type: i64,
        audio_type: &str,
        stream_connection_id: i64,
        audio_format: u64,
    ) -> Result<(u16, u16), SimError> {
        let mut stream = Dictionary::new();
        stream.insert("type".into(), Value::Integer(stream_type.into()));
        stream.insert("audioType".into(), audio_type.into());
        stream.insert(
            "streamConnectionID".into(),
            Value::Integer(stream_connection_id.into()),
        );
        stream.insert("audioFormat".into(), Value::Integer(audio_format.into()));
        stream.insert("audioLatencyMs".into(), Value::Integer(50.into()));
        let response = self.setup_streams(vec![stream]).await?;
        let echoed = response
            .get("streamConnectionID")
            .and_then(Value::as_signed_integer);
        if echoed != Some(stream_connection_id) {
            return Err(protocol(format!(
                "audio SETUP reply does not echo streamConnectionID {stream_connection_id}: \
                 {response:?}"
            )));
        }
        Ok((
            stream_port(&response, "dataPort")?,
            stream_port(&response, "controlPort")?,
        ))
    }

    /// Stream-level SETUP of the iAP2 tunnel (type 130) as iOS 27 sends it (no
    /// `streamConnectionID`); returns the data port. Like the phone, it does not accept a
    /// reply without a `streamID`.
    pub async fn setup_iap2_tunnel(&mut self, seed: i64) -> Result<u16, SimError> {
        let mut stream = Dictionary::new();
        stream.insert("type".into(), Value::Integer(130.into()));
        stream.insert("controlType".into(), Value::Integer(2.into()));
        stream.insert("channelID".into(), "02:00:00:00:00:01-RCS-1".into());
        stream.insert("seed".into(), Value::Integer(seed.into()));
        stream.insert(
            "clientUUID".into(),
            "48E574D0-6F6B-491D-856D-4042145DD10B".into(),
        );
        stream.insert("clientTypeUUID".into(), IAP2_TUNNEL_CLIENT_TYPE.into());
        stream.insert("wantsDedicatedSocket".into(), true.into());
        stream.insert("sendMessageAsIs".into(), true.into());
        let response = self.setup_streams(vec![stream]).await?;
        if response
            .get("streamID")
            .and_then(Value::as_unsigned_integer)
            .is_none_or(|id| id > u64::from(u32::MAX))
        {
            return Err(protocol(format!(
                "tunnel SETUP reply has no 32-bit streamID: {response:?}"
            )));
        }
        stream_port(&response, "dataPort")
    }

    /// SETUP of a session with a telephony stream that takes the car's microphone (`input`),
    /// its audio going to `data_port` on the phone, in one request; returns the stream's
    /// `dataPort`.
    pub async fn setup_session_with_microphone(
        &mut self,
        stream_connection_id: i64,
        audio_format: u64,
        data_port: u16,
    ) -> Result<u16, SimError> {
        let mut stream = Dictionary::new();
        stream.insert("type".into(), Value::Integer(100.into()));
        stream.insert("audioType".into(), "telephony".into());
        stream.insert(
            "streamConnectionID".into(),
            Value::Integer(stream_connection_id.into()),
        );
        stream.insert("audioFormat".into(), Value::Integer(audio_format.into()));
        stream.insert("input".into(), true.into());
        stream.insert("dataPort".into(), Value::Integer(data_port.into()));
        let response = self.setup_streams(vec![stream]).await?;
        stream_port(&response, "dataPort")
    }

    async fn setup_streams(&mut self, streams: Vec<Dictionary>) -> Result<Dictionary, SimError> {
        let mut body = Dictionary::new();
        body.insert(
            "streams".into(),
            Value::Array(streams.into_iter().map(Value::Dictionary).collect()),
        );
        let response = self.setup(body).await?;
        response
            .get("streams")
            .and_then(Value::as_array)
            .and_then(|a| a.first())
            .and_then(Value::as_dictionary)
            .cloned()
            .ok_or_else(|| protocol("SETUP response lacks streams"))
    }

    /// `GET /info`.
    pub async fn info(&mut self) -> Result<Dictionary, SimError> {
        let response = self
            .expect_ok(Request::new("GET", "/info", "RTSP/1.0"))
            .await?;
        plist::from_bytes::<Value>(&response.body)
            .ok()
            .and_then(Value::into_dictionary)
            .ok_or_else(|| protocol("/info is not a dictionary"))
    }

    /// `RECORD`.
    pub async fn record(&mut self) -> Result<(), SimError> {
        let uri = format!("rtsp://{}/{}", self.target, 1_234_567);
        self.expect_ok(Request::new("RECORD", &uri, "RTSP/1.0"))
            .await
            .map(|_| ())
    }

    /// `POST /command` from the phone.
    pub async fn command(&mut self, kind: &str, params: Dictionary) -> Result<(), SimError> {
        let mut body = Dictionary::new();
        body.insert("type".into(), kind.into());
        body.insert("params".into(), Value::Dictionary(params));
        let request = Request::new("POST", "/command", "RTSP/1.0")
            .with_body(CONTENT_TYPE_PLIST, plist_bytes(body));
        self.expect_ok(request).await.map(|_| ())
    }

    /// `POST /feedback`.
    pub async fn feedback(&mut self) -> Result<(), SimError> {
        self.feedback_streams().await.map(|_| ())
    }

    /// `POST /feedback`, returning the `streams` of the receiver's reply (none for an empty
    /// reply): what each audio stream is playing.
    pub async fn feedback_streams(&mut self) -> Result<Vec<Dictionary>, SimError> {
        let response = self
            .expect_ok(Request::new("POST", "/feedback", "RTSP/1.0"))
            .await?;
        if response.body.is_empty() {
            return Ok(Vec::new());
        }
        let body = plist::from_bytes::<Value>(&response.body)
            .ok()
            .and_then(Value::into_dictionary)
            .ok_or_else(|| protocol("/feedback reply is not a dictionary"))?;
        body.get("streams")
            .and_then(Value::as_array)
            .ok_or_else(|| protocol("/feedback reply lacks streams"))?
            .iter()
            .map(|entry| {
                entry
                    .as_dictionary()
                    .cloned()
                    .ok_or_else(|| protocol("/feedback stream is not a dictionary"))
            })
            .collect()
    }

    /// `TEARDOWN`; `None` tears down the whole session.
    pub async fn teardown(&mut self, stream_type: Option<i64>) -> Result<(), SimError> {
        let uri = format!("rtsp://{}/{}", self.target, 1_234_567);
        let mut body = Dictionary::new();
        if let Some(kind) = stream_type {
            let mut stream = Dictionary::new();
            stream.insert("type".into(), Value::Integer(kind.into()));
            body.insert(
                "streams".into(),
                Value::Array(vec![Value::Dictionary(stream)]),
            );
        }
        let request = Request::new("TEARDOWN", &uri, "RTSP/1.0")
            .with_body(CONTENT_TYPE_PLIST, plist_bytes(body));
        self.expect_ok(request).await.map(|_| ())
    }
}

fn stream_port(stream: &Dictionary, key: &str) -> Result<u16, SimError> {
    stream
        .get(key)
        .and_then(Value::as_signed_integer)
        .and_then(|p| u16::try_from(p).ok())
        .ok_or_else(|| protocol(format!("stream response lacks {key}")))
}

fn plist_bytes(dict: Dictionary) -> Vec<u8> {
    let mut out = Vec::new();
    let _ = plist::to_writer_binary(&mut out, &Value::Dictionary(dict));
    out
}

/// The event channel from the phone's side: receives the receiver's commands and answers 200.
#[derive(Debug)]
pub struct EventClient {
    stream: TcpStream,
    decoder: rtsp::Decoder,
    encryptor: Encryptor,
    decryptor: Decryptor,
}

impl EventClient {
    /// Connects to the receiver's event port.
    pub async fn connect(target: SocketAddr, shared: &[u8; 32]) -> Result<Self, SimError> {
        let stream = TcpStream::connect(target).await?;
        let keys = keys::events(shared);
        Ok(Self {
            stream,
            decoder: rtsp::Decoder::new(),
            // The receiver encrypts with its "encrypt" key; the phone decrypts with it.
            encryptor: Encryptor::new(*keys.decrypt),
            decryptor: Decryptor::new(*keys.encrypt),
        })
    }

    /// Answers every command from now on in a task of its own and hands each body to the
    /// receiver returned, until the channel fails; the last item is the error that ended it
    /// (the channel closing, or something malformed from the receiver).
    pub fn forward(mut self) -> tokio::sync::mpsc::UnboundedReceiver<Result<Dictionary, SimError>> {
        let (tx, rx) = tokio::sync::mpsc::unbounded_channel();
        tokio::spawn(async move {
            loop {
                let command = self.next_command().await;
                let failed = command.is_err();
                if tx.send(command).is_err() || failed {
                    break;
                }
            }
        });
        rx
    }

    /// Waits for the next command from the receiver, answers it with 200, and returns its body.
    pub async fn next_command(&mut self) -> Result<Dictionary, SimError> {
        let mut buffer = BytesMut::with_capacity(4096);
        loop {
            match self.decoder.next_message() {
                Ok(Some(rtsp::Message::Request(request))) => {
                    let reply = Response::to(&request, 200).encode();
                    self.stream
                        .write_all(&self.encryptor.encrypt(&reply))
                        .await?;
                    return plist::from_bytes::<Value>(&request.body)
                        .ok()
                        .and_then(Value::into_dictionary)
                        .ok_or_else(|| protocol("command body is not a dictionary"));
                }
                Ok(Some(rtsp::Message::Response(_))) => {}
                Ok(None) => {
                    if self.stream.read_buf(&mut buffer).await? == 0 {
                        return Err(protocol("event channel closed"));
                    }
                    self.decryptor.extend(&buffer.split());
                    let plaintext = self
                        .decryptor
                        .decrypt_available()
                        .map_err(|_| protocol("event decrypt failed"))?;
                    self.decoder.extend(&plaintext);
                }
                Err(err) => return Err(protocol(err.to_string())),
            }
        }
    }
}

/// Sends screen-stream messages to the receiver.
#[derive(Debug)]
pub struct ScreenSender {
    stream: TcpStream,
    encoder: ScreenEncoder,
}

impl ScreenSender {
    /// Connects to the screen data port; frames are sealed with the stream's output key.
    pub async fn connect(
        target: SocketAddr,
        shared: &[u8; 32],
        stream_connection_id: i64,
    ) -> Result<Self, SimError> {
        let stream = TcpStream::connect(target).await?;
        let keys = keys::data_stream(shared, stream_connection_id.cast_unsigned());
        Ok(Self {
            stream,
            encoder: ScreenEncoder::new(Some(*keys.decrypt)),
        })
    }

    /// Sends the `avcC` configuration.
    pub async fn send_config(
        &mut self,
        avcc: &[u8],
        width: f32,
        height: f32,
    ) -> Result<(), SimError> {
        let message = self.encoder.config(avcc, width, height);
        self.stream.write_all(&message).await.map_err(Into::into)
    }

    /// Sends one frame (length-prefixed NAL units).
    pub async fn send_frame(&mut self, data: &[u8], timestamp: u64) -> Result<(), SimError> {
        let message = self.encoder.frame(data, timestamp);
        self.stream.write_all(&message).await.map_err(Into::into)
    }
}

/// Sends RTP audio to the receiver.
#[derive(Debug)]
pub struct AudioSender {
    socket: UdpSocket,
    target: SocketAddr,
    encryptor: RtpEncryptor,
}

impl AudioSender {
    /// Prepares a sender for the stream's data port.
    pub async fn new(
        target: SocketAddr,
        shared: &[u8; 32],
        stream_connection_id: i64,
        stream_type: u8,
    ) -> Result<Self, SimError> {
        let bind: SocketAddr = if target.is_ipv4() {
            "0.0.0.0:0"
        } else {
            "[::]:0"
        }
        .parse()
        .map_err(|_| protocol("bind address"))?;
        let socket = UdpSocket::bind(bind).await?;
        let keys = keys::data_stream(shared, stream_connection_id.cast_unsigned());
        Ok(Self {
            socket,
            target,
            encryptor: RtpEncryptor::new(*keys.decrypt, stream_type, 0x1234_5678, 1),
        })
    }

    /// Sends one packet.
    pub async fn send(&mut self, timestamp: u32, payload: &[u8]) -> Result<(), SimError> {
        let packet = self.encryptor.seal(timestamp, payload);
        self.socket.send_to(&packet, self.target).await?;
        Ok(())
    }
}

/// Where the simulated phone's clock starts: like an iPhone's, it has a base of its own (an
/// hour of uptime, say), far from the receiver's wall clock.
const PHONE_CLOCK_START: NtpTime = NtpTime(3600 << 32);

/// The phone's clock (NTP 32.32), as its timing replies carry it.
#[derive(Debug, Clone, Copy)]
struct PhoneClock {
    started: std::time::Instant,
}

impl PhoneClock {
    fn now(self) -> NtpTime {
        let elapsed = i128::try_from(self.started.elapsed().as_nanos()).unwrap_or(i128::MAX);
        PHONE_CLOCK_START.add_nanos(elapsed)
    }
}

/// The phone's timing port: answers the receiver's clock-sync requests on the phone's
/// clock ([`TimingResponder::now`]).
#[derive(Debug)]
pub struct TimingResponder {
    port: u16,
    clock: PhoneClock,
    task: tokio::task::JoinHandle<()>,
}

impl TimingResponder {
    /// Binds a UDP port on `ip` and answers every request that arrives on it.
    pub async fn spawn(ip: std::net::IpAddr) -> Result<Self, SimError> {
        let socket = UdpSocket::bind(SocketAddr::new(ip, 0)).await?;
        let port = socket.local_addr()?.port();
        let clock = PhoneClock {
            started: std::time::Instant::now(),
        };
        let task = tokio::spawn(async move {
            let mut buffer = [0u8; 128];
            while let Ok((len, from)) = socket.recv_from(&mut buffer).await {
                let received = clock.now();
                if let Some(packet) = TimingPacket::decode(&buffer[..len])
                    && packet.kind == TYPE_REQUEST
                {
                    let reply = packet.respond(received, clock.now());
                    let _ = socket.send_to(&reply.encode(), from).await;
                }
            }
        });
        Ok(Self { port, clock, task })
    }

    /// The bound port, for the session SETUP's `timingPort`.
    pub fn port(&self) -> u16 {
        self.port
    }

    /// The phone's clock now. Its base is unrelated to the receiver's clock, as on an
    /// iPhone, so a time the receiver reports on the phone's clock (`/feedback`,
    /// `hidSendReport`) matches it only through the timing exchange.
    pub fn now(&self) -> NtpTime {
        self.clock.now()
    }
}

impl Drop for TimingResponder {
    fn drop(&mut self) {
        self.task.abort();
    }
}

/// The phone's end of the iAP2 tunnel (data stream type 130), as on iOS 27: the phone
/// writes its iAP2 packets here, each in a data-stream message, and reads the receiver's
/// from `iAPSendMessage` commands on the event channel ([`EventClient::forward`]).
#[derive(Debug)]
pub struct TunnelClient {
    stream: TcpStream,
    encryptor: Encryptor,
}

impl TunnelClient {
    /// Connects to the tunnel's data port; keys are salted with the SETUP `seed`.
    pub async fn connect(
        target: SocketAddr,
        shared: &[u8; 32],
        seed: i64,
    ) -> Result<Self, SimError> {
        let stream = TcpStream::connect(target).await?;
        let keys = keys::data_stream(shared, seed.cast_unsigned());
        Ok(Self {
            stream,
            encryptor: Encryptor::new(*keys.decrypt),
        })
    }

    /// Sends one iAP2 packet to the receiver.
    pub async fn send(&mut self, packet: &[u8]) -> Result<(), SimError> {
        let sealed = self.encryptor.encrypt(&data_message(packet));
        self.stream.write_all(&sealed).await.map_err(Into::into)
    }
}

/// One packet in the message iOS 27 wraps it in: u32 BE length (header included), "asyn"
/// padded to 12 bytes, "comm", a zero u64 sequence number and u32 padding, then the packet.
pub fn data_message(packet: &[u8]) -> Vec<u8> {
    let len = u32::try_from(32 + packet.len()).unwrap_or(u32::MAX);
    let mut out = len.to_be_bytes().to_vec();
    out.extend_from_slice(b"asyn\0\0\0\0\0\0\0\0comm");
    out.extend_from_slice(&[0; 12]);
    out.extend_from_slice(packet);
    out
}

/// The iAP2 bytes of an `iAPSendMessage` command from the receiver, if it is one.
pub fn iap2_payload(command: &Dictionary) -> Option<Vec<u8>> {
    if command.get("type").and_then(Value::as_string) != Some("iAPSendMessage") {
        return None;
    }
    command
        .get("params")
        .and_then(Value::as_dictionary)
        .and_then(|p| p.get("data"))
        .and_then(Value::as_data)
        .map(<[u8]>::to_vec)
}

impl TunnelClient {
    /// The local address of the tunnel connection.
    pub fn local_addr(&self) -> std::io::Result<SocketAddr> {
        self.stream.local_addr()
    }

    /// Runs a simulated iPhone's iAP2 side until the bootstrap completes (identification
    /// accepted, authentication passed, Wi-Fi and start-session received) or `limit`
    /// passes, and returns what the device saw. It writes to the tunnel and reads the
    /// receiver's `iAPSendMessage` commands from `commands` ([`EventClient::forward`]),
    /// passing over the others. The accessory on the receiver starts the link.
    pub async fn run_device(
        &mut self,
        commands: &mut tokio::sync::mpsc::UnboundedReceiver<Result<Dictionary, SimError>>,
        config: carplay_iap2::device::DeviceConfig,
        limit: std::time::Duration,
    ) -> Result<carplay_iap2::device::DeviceSummary, SimError> {
        use std::time::Instant;
        let mut device = carplay_iap2::device::Device::new(config);
        let deadline = Instant::now() + limit;
        loop {
            while let Some(data) = device.poll_transmit(Instant::now()) {
                self.send(&data).await?;
            }
            while device.poll_event().is_some() {}
            let summary = device.summary();
            if summary.bootstrap_complete() && summary.start_session.is_some() {
                return Ok(summary.clone());
            }
            let now = Instant::now();
            if now >= deadline {
                return Ok(summary.clone());
            }
            let wake = device.poll_timeout().map_or(deadline, |t| t.min(deadline));
            tokio::select! {
                command = commands.recv() => {
                    let command = command.ok_or_else(|| protocol("event channel closed"))??;
                    if let Some(data) = iap2_payload(&command) {
                        device.handle_input(&data, Instant::now());
                    }
                }
                () = tokio::time::sleep_until(tokio::time::Instant::from_std(wake)) => {
                    device.handle_timeout(Instant::now());
                }
            }
        }
    }
}

impl ControlClient {
    /// The local address of the control connection (the phone's address on the network).
    pub fn local_addr(&self) -> std::io::Result<SocketAddr> {
        self.stream.local_addr()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A receiver bug that breaks the event channel (here a command whose body is no
    /// plist) must reach the test as what it is, not as the channel closing.
    #[tokio::test]
    async fn forward_ends_with_the_error_that_stopped_it() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let target = listener.local_addr().unwrap();
        let shared = [9u8; 32];
        let receiver = tokio::spawn(async move {
            let (mut stream, _) = listener.accept().await.unwrap();
            let mut encryptor = Encryptor::new(*keys::events(&shared).encrypt);
            let command = Request::new("POST", "/command", "RTSP/1.0")
                .with_body(CONTENT_TYPE_PLIST, &b"not a plist"[..]);
            stream
                .write_all(&encryptor.encrypt(&command.encode()))
                .await
                .unwrap();
            // Left open: the error, not the connection, ends the channel.
            stream
        });
        let mut commands = EventClient::connect(target, &shared)
            .await
            .unwrap()
            .forward();
        match commands.recv().await {
            Some(Err(SimError::Protocol(message))) => {
                assert_eq!(message, "command body is not a dictionary");
            }
            other => panic!("expected the protocol error, got {other:?}"),
        }
        assert!(commands.recv().await.is_none());
        drop(receiver.await.unwrap());
    }
}
