//! The event channel: the phone connects to our `eventPort`; on it *we* are the RTSP client
//! sending `POST /command` (touch reports, UI requests, …), and we also answer any request
//! the phone sends there.

use std::sync::Arc;

use bytes::BytesMut;
use carplay_hap::channel::{Decryptor, Encryptor};
use carplay_hap::keys::ChannelKeys;
use plist::{Dictionary, Value};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;
use tokio::sync::mpsc;
use tracing::{debug, info, warn};

use super::SessionId;
use super::control::{ACCEPT_TIMEOUT, handle_phone_command};
use crate::plist_ext::{dictionary_to_binary, parse_dictionary};
use crate::rtsp::{self, CONTENT_TYPE_PLIST, Request, Response};
use crate::server::Context;

/// A command for the phone.
#[derive(Debug)]
pub(crate) enum EventCommand {
    /// The body, sent as-is: `{type, params}` from [`EventCommand::command`], or flat for
    /// `hidSendReport`.
    Raw(Dictionary),
}

impl EventCommand {
    /// `{type, params}`.
    pub(crate) fn command(kind: &str, params: Option<Dictionary>) -> Self {
        let mut body = Dictionary::new();
        body.insert("type".into(), kind.into());
        if let Some(params) = params {
            body.insert("params".into(), Value::Dictionary(params));
        }
        Self::Raw(body)
    }

    fn into_body(self) -> Dictionary {
        match self {
            Self::Raw(body) => body,
        }
    }
}

pub(crate) async fn run_event_channel(
    listener: TcpListener,
    keys: ChannelKeys,
    id: SessionId,
    ctx: Arc<Context>,
    mut commands: mpsc::UnboundedReceiver<EventCommand>,
) {
    let stream = match tokio::time::timeout(ACCEPT_TIMEOUT, listener.accept()).await {
        Ok(Ok((stream, peer))) => {
            info!(session = id.0, %peer, "event channel connected");
            stream
        }
        Ok(Err(err)) => {
            warn!(session = id.0, %err, "event channel accept failed");
            return;
        }
        Err(_) => {
            warn!(session = id.0, "phone never connected to the event channel");
            return;
        }
    };
    drop(listener);
    let _ = stream.set_nodelay(true);
    let (mut reader, mut writer) = stream.into_split();
    let mut encryptor = Encryptor::new(*keys.encrypt);
    let mut decryptor = Decryptor::new(*keys.decrypt);
    let mut decoder = rtsp::Decoder::new();
    let mut buffer = BytesMut::with_capacity(4096);
    let mut cseq: u64 = 0;
    loop {
        tokio::select! {
            read = reader.read_buf(&mut buffer) => {
                match read {
                    Ok(0) => {
                        debug!(session = id.0, "event channel closed by phone");
                        return;
                    }
                    Ok(_) => {}
                    Err(err) => {
                        debug!(session = id.0, %err, "event channel read error");
                        return;
                    }
                }
                decryptor.extend(&buffer.split());
                let Ok(plaintext) = decryptor.decrypt_available() else {
                    warn!(session = id.0, "event channel failed authentication");
                    return;
                };
                decoder.extend(&plaintext);
                loop {
                    match decoder.next_message() {
                        Ok(Some(rtsp::Message::Response(response))) => {
                            if response.status != 200 {
                                debug!(session = id.0, status = response.status, "phone rejected a command");
                            }
                        }
                        Ok(Some(rtsp::Message::Request(request))) => {
                            // Everything here gets an answer; phones stall otherwise.
                            if request.path() == "/command"
                                && let Ok(dict) = parse_dictionary(&request.body)
                            {
                                handle_phone_command(id, &ctx, &dict);
                            }
                            let reply = Response::to(&request, 200).encode();
                            if writer.write_all(&encryptor.encrypt(&reply)).await.is_err() {
                                return;
                            }
                        }
                        Ok(None) => break,
                        Err(err) => {
                            warn!(session = id.0, %err, "malformed event-channel message");
                            return;
                        }
                    }
                }
            }
            command = commands.recv() => {
                let Some(command) = command else { return };
                let request = Request::new("POST", "/command", "RTSP/1.0");
                let mut request = request.with_body(CONTENT_TYPE_PLIST, dictionary_to_binary(command.into_body()));
                request.headers.set("CSeq", cseq.to_string());
                cseq += 1;
                if writer.write_all(&encryptor.encrypt(&request.encode())).await.is_err() {
                    return;
                }
            }
        }
    }
}
