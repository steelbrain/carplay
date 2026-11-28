//! RTSP/HTTP-style message framing used on the control, event and invite connections.
//!
//! ```text
//! METHOD uri PROTOCOL\r\n        (request)    or    PROTOCOL status reason\r\n   (response)
//! Header: value\r\n ...
//! \r\n
//! body (Content-Length bytes)
//! ```

use bytes::{Buf, Bytes, BytesMut};

/// Largest header block accepted.
const MAX_HEADER_LEN: usize = 32 * 1024;
/// Largest body accepted (the phone may send PNG corner masks in SET_PARAMETER).
const MAX_BODY_LEN: usize = 16 * 1024 * 1024;

/// Content type of binary property lists.
pub const CONTENT_TYPE_PLIST: &str = "application/x-apple-binary-plist";
/// Content type of pairing messages.
pub const CONTENT_TYPE_TLV8: &str = "application/pairing+tlv8";
/// Content type of raw bytes.
pub const CONTENT_TYPE_OCTETS: &str = "application/octet-stream";
/// Content type of GET/SET_PARAMETER bodies.
pub const CONTENT_TYPE_PARAMETERS: &str = "text/parameters";

/// Ordered header list with case-insensitive lookup.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Headers(Vec<(String, String)>);

impl Headers {
    /// No headers.
    pub fn new() -> Self {
        Self::default()
    }

    /// First value of `name`, compared case-insensitively.
    pub fn get(&self, name: &str) -> Option<&str> {
        self.0
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(name))
            .map(|(_, v)| v.as_str())
    }

    /// Replaces every `name` header with one `value`.
    pub fn set(&mut self, name: &str, value: impl Into<String>) {
        self.0.retain(|(k, _)| !k.eq_ignore_ascii_case(name));
        self.0.push((name.to_owned(), value.into()));
    }

    /// Iterates in order.
    pub fn iter(&self) -> impl Iterator<Item = (&str, &str)> {
        self.0.iter().map(|(k, v)| (k.as_str(), v.as_str()))
    }

    fn encode_into(&self, out: &mut Vec<u8>) {
        for (name, value) in &self.0 {
            out.extend_from_slice(name.as_bytes());
            out.extend_from_slice(b": ");
            out.extend_from_slice(value.as_bytes());
            out.extend_from_slice(b"\r\n");
        }
    }
}

/// A request.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Request {
    /// Method, e.g. `SETUP` or `POST`.
    pub method: String,
    /// Request URI as sent (absolute or relative).
    pub uri: String,
    /// Protocol, e.g. `RTSP/1.0` or `HTTP/1.1`.
    pub protocol: String,
    /// Headers.
    pub headers: Headers,
    /// Body.
    pub body: Bytes,
}

impl Request {
    /// A request with no headers or body.
    pub fn new(method: &str, uri: &str, protocol: &str) -> Self {
        Self {
            method: method.to_owned(),
            uri: uri.to_owned(),
            protocol: protocol.to_owned(),
            headers: Headers::new(),
            body: Bytes::new(),
        }
    }

    /// Sets the body and its `Content-Type`/`Content-Length` headers.
    #[must_use]
    pub fn with_body(mut self, content_type: &str, body: impl Into<Bytes>) -> Self {
        self.body = body.into();
        self.headers.set("Content-Type", content_type);
        self
    }

    /// The path component of the URI: scheme and authority stripped, query removed.
    /// `rtsp://10.0.0.1:7000/info?x` and `/info` both give `/info`.
    pub fn path(&self) -> &str {
        let uri = self.uri.as_str();
        let without_scheme = uri.split_once("://").map_or(uri, |(_, rest)| {
            rest.find('/').map_or("/", |slash| &rest[slash..])
        });
        without_scheme
            .split_once('?')
            .map_or(without_scheme, |(path, _)| path)
    }

    /// The `CSeq` header, if any.
    pub fn cseq(&self) -> Option<&str> {
        self.headers.get("CSeq")
    }

    /// Serializes, setting `Content-Length`.
    pub fn encode(&self) -> Vec<u8> {
        let mut out = Vec::with_capacity(128 + self.body.len());
        out.extend_from_slice(
            format!("{} {} {}\r\n", self.method, self.uri, self.protocol).as_bytes(),
        );
        let mut headers = self.headers.clone();
        headers.set("Content-Length", self.body.len().to_string());
        headers.encode_into(&mut out);
        out.extend_from_slice(b"\r\n");
        out.extend_from_slice(&self.body);
        out
    }
}

/// A response.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Response {
    /// Protocol, e.g. `RTSP/1.0`.
    pub protocol: String,
    /// Status code.
    pub status: u16,
    /// Reason phrase.
    pub reason: String,
    /// Headers.
    pub headers: Headers,
    /// Body.
    pub body: Bytes,
}

impl Response {
    /// A response to `request`, echoing its protocol and `CSeq`.
    pub fn to(request: &Request, status: u16) -> Self {
        let mut headers = Headers::new();
        if let Some(cseq) = request.cseq() {
            headers.set("CSeq", cseq);
        }
        Self {
            protocol: request.protocol.clone(),
            status,
            reason: reason_phrase(status).to_owned(),
            headers,
            body: Bytes::new(),
        }
    }

    /// Sets the body and its `Content-Type` header.
    #[must_use]
    pub fn with_body(mut self, content_type: &str, body: impl Into<Bytes>) -> Self {
        self.body = body.into();
        self.headers.set("Content-Type", content_type);
        self
    }

    /// Adds a header.
    #[must_use]
    pub fn with_header(mut self, name: &str, value: impl Into<String>) -> Self {
        self.headers.set(name, value);
        self
    }

    /// Serializes, setting `Content-Length`.
    pub fn encode(&self) -> Vec<u8> {
        let mut out = Vec::with_capacity(128 + self.body.len());
        out.extend_from_slice(
            format!("{} {} {}\r\n", self.protocol, self.status, self.reason).as_bytes(),
        );
        let mut headers = self.headers.clone();
        headers.set("Content-Length", self.body.len().to_string());
        headers.encode_into(&mut out);
        out.extend_from_slice(b"\r\n");
        out.extend_from_slice(&self.body);
        out
    }
}

/// Standard reason phrase for the status codes this crate emits.
pub fn reason_phrase(status: u16) -> &'static str {
    match status {
        200 => "OK",
        400 => "Bad Request",
        403 => "Forbidden",
        404 => "Not Found",
        405 => "Method Not Allowed",
        406 => "Not Acceptable",
        453 => "Not Enough Bandwidth",
        455 => "Method Not Valid in This State",
        470 => "Connection Authorization Required",
        500 => "Internal Server Error",
        501 => "Not Implemented",
        _ => "Unknown",
    }
}

/// Malformed message.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum ParseError {
    /// The start line is not valid.
    #[error("malformed start line")]
    StartLine,
    /// A header line has no colon or is not UTF-8.
    #[error("malformed header line")]
    Header,
    /// `Content-Length` is not a number.
    #[error("invalid Content-Length")]
    ContentLength,
    /// Header block or body exceeds the limits.
    #[error("message too large")]
    TooLarge,
}

/// Incremental decoder for either requests or responses. Each byte is looked at once
/// however the message arrives: the search for the blank line resumes where it stopped, and
/// the header block is parsed once, not again for each read of its body.
#[derive(Debug)]
pub struct Decoder {
    buffer: BytesMut,
    /// The start of `buffer` already searched for the blank line.
    searched: usize,
    /// The parsed header block of a message whose body has not all arrived; `buffer` then
    /// starts at its body.
    head: Option<Head>,
    /// Largest body accepted.
    max_body_len: usize,
}

impl Default for Decoder {
    fn default() -> Self {
        Self {
            buffer: BytesMut::new(),
            searched: 0,
            head: None,
            max_body_len: MAX_BODY_LEN,
        }
    }
}

#[derive(Debug)]
struct Head {
    start: StartLine,
    headers: Headers,
    body_len: usize,
}

#[derive(Debug)]
enum StartLine {
    Request {
        method: String,
        uri: String,
        protocol: String,
    },
    Response {
        protocol: String,
        status: u16,
        reason: String,
    },
}

/// A decoded message.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Message {
    /// A request.
    Request(Request),
    /// A response.
    Response(Response),
}

impl Decoder {
    /// An empty decoder.
    pub fn new() -> Self {
        Self::default()
    }

    /// Appends received bytes.
    pub fn extend(&mut self, data: &[u8]) {
        self.buffer.extend_from_slice(data);
    }

    /// Bytes buffered but not yet decoded, after a header block already parsed.
    pub fn buffered(&self) -> usize {
        self.buffer.len()
    }

    /// Refuses bodies over `max` bytes (at most the default, 16 MiB), also of a message whose
    /// header block has already arrived.
    pub fn set_max_body_len(&mut self, max: usize) {
        self.max_body_len = max.min(MAX_BODY_LEN);
    }

    /// Decodes the next complete message.
    pub fn next_message(&mut self) -> Result<Option<Message>, ParseError> {
        let head = if let Some(head) = self.head.take() {
            head
        } else {
            // The blank line may have begun in the last three bytes searched.
            let from = self.searched.saturating_sub(3);
            let Some(found) = find(&self.buffer[from..], b"\r\n\r\n") else {
                self.searched = self.buffer.len();
                if self.buffer.len() > MAX_HEADER_LEN + 3 {
                    return Err(ParseError::TooLarge);
                }
                return Ok(None);
            };
            let header_end = from + found;
            // Also when the whole block came in one read.
            if header_end > MAX_HEADER_LEN {
                return Err(ParseError::TooLarge);
            }
            let head = parse_head(&self.buffer[..header_end])?;
            self.buffer.advance(header_end + 4);
            self.searched = 0;
            head
        };
        if head.body_len > self.max_body_len {
            return Err(ParseError::TooLarge);
        }
        if self.buffer.len() < head.body_len {
            self.head = Some(head);
            return Ok(None);
        }
        let Head {
            start,
            headers,
            body_len,
        } = head;
        let body = self.buffer.split_to(body_len).freeze();
        Ok(Some(match start {
            StartLine::Request {
                method,
                uri,
                protocol,
            } => Message::Request(Request {
                method,
                uri,
                protocol,
                headers,
                body,
            }),
            StartLine::Response {
                protocol,
                status,
                reason,
            } => Message::Response(Response {
                protocol,
                status,
                reason,
                headers,
                body,
            }),
        }))
    }
}

/// Parses a header block, without its blank line.
fn parse_head(block: &[u8]) -> Result<Head, ParseError> {
    let block = std::str::from_utf8(block).map_err(|_| ParseError::Header)?;
    let mut lines = block.split("\r\n");
    let start = parse_start_line(lines.next().ok_or(ParseError::StartLine)?)?;
    let mut headers = Headers::new();
    for line in lines {
        let (name, value) = line.split_once(':').ok_or(ParseError::Header)?;
        headers
            .0
            .push((name.trim().to_owned(), value.trim().to_owned()));
    }
    let body_len = match headers.get("Content-Length") {
        Some(value) => value
            .parse::<usize>()
            .map_err(|_| ParseError::ContentLength)?,
        None => 0,
    };
    Ok(Head {
        start,
        headers,
        body_len,
    })
}

fn parse_start_line(line: &str) -> Result<StartLine, ParseError> {
    let mut parts = line.splitn(3, ' ');
    let first = parts.next().ok_or(ParseError::StartLine)?;
    let second = parts.next().ok_or(ParseError::StartLine)?;
    let third = parts.next().unwrap_or("");
    if first.starts_with("RTSP/") || first.starts_with("HTTP/") {
        let status = second.parse().map_err(|_| ParseError::StartLine)?;
        Ok(StartLine::Response {
            protocol: first.to_owned(),
            status,
            reason: third.to_owned(),
        })
    } else {
        if first.is_empty() || second.is_empty() || third.is_empty() {
            return Err(ParseError::StartLine);
        }
        Ok(StartLine::Request {
            method: first.to_owned(),
            uri: second.to_owned(),
            protocol: third.to_owned(),
        })
    }
}

fn find(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    haystack.windows(needle.len()).position(|w| w == needle)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decodes_pipelined_requests_byte_at_a_time() {
        let wire = b"POST /pair-setup RTSP/1.0\r\nCSeq: 0\r\nContent-Type: application/octet-stream\r\nContent-Length: 3\r\nX-Apple-HKP: 0\r\n\r\nabcGET /info RTSP/1.0\r\nCSeq: 1\r\n\r\n";
        let mut decoder = Decoder::new();
        let mut messages = Vec::new();
        for byte in wire {
            decoder.extend(&[*byte]);
            while let Some(message) = decoder.next_message().unwrap() {
                messages.push(message);
            }
        }
        assert_eq!(messages.len(), 2);
        let Message::Request(first) = &messages[0] else {
            panic!("request expected")
        };
        assert_eq!(first.method, "POST");
        assert_eq!(first.path(), "/pair-setup");
        assert_eq!(first.cseq(), Some("0"));
        assert_eq!(first.headers.get("x-apple-hkp"), Some("0"));
        assert_eq!(first.body.as_ref(), b"abc");
        let Message::Request(second) = &messages[1] else {
            panic!("request expected")
        };
        assert_eq!(second.path(), "/info");
        assert!(second.body.is_empty());
    }

    /// Pipelined messages of either kind, each with its own Content-Length (or none), one body
    /// holding a blank line.
    const PIPELINED: &[u8] =
        b"POST /pair-verify RTSP/1.0\r\nCSeq: 3\r\nContent-Length: 4\r\n\r\n\r\n\r\n\
        RTSP/1.0 200 OK\r\ncontent-length: 7\r\nCSeq: 0\r\n\r\nbplist0\
        GET /info RTSP/1.0\r\nCSeq: 4\r\n\r\n\
        SETUP rtsp://10.0.0.1/1 RTSP/1.0\r\nContent-Length: 0\r\n\r\n\
        RECORD rtsp://10.0.0.1/1 RTSP/1.0\r\nCONTENT-LENGTH: 2\r\nX-Empty:\r\n\r\nab";

    /// Every message in `chunks`, fed in that order, decoded as soon as it is complete.
    fn decode_chunks<'a>(chunks: impl IntoIterator<Item = &'a [u8]>) -> Vec<Message> {
        let mut decoder = Decoder::new();
        let mut messages = Vec::new();
        for chunk in chunks {
            decoder.extend(chunk);
            while let Some(message) = decoder.next_message().unwrap() {
                messages.push(message);
            }
        }
        assert_eq!(decoder.buffered(), 0);
        messages
    }

    /// However the bytes are split into reads, the messages are the same as from one read.
    #[test]
    fn any_split_decodes_as_one_read_does() {
        let whole = decode_chunks([PIPELINED]);
        assert_eq!(whole.len(), 5);
        let bodies: Vec<&[u8]> = whole
            .iter()
            .map(|message| match message {
                Message::Request(request) => request.body.as_ref(),
                Message::Response(response) => response.body.as_ref(),
            })
            .collect();
        assert_eq!(
            bodies,
            [&b"\r\n\r\n"[..], b"bplist0", b"", b"", b"ab"],
            "each body by its own length"
        );
        let Message::Request(record) = &whole[4] else {
            panic!("request expected")
        };
        assert_eq!(record.headers.get("x-empty"), Some(""));
        for first in 0..=PIPELINED.len() {
            for second in first..=PIPELINED.len() {
                let chunks = [
                    &PIPELINED[..first],
                    &PIPELINED[first..second],
                    &PIPELINED[second..],
                ];
                assert_eq!(
                    decode_chunks(chunks),
                    whole,
                    "split at {first} and {second}"
                );
            }
        }
        assert_eq!(
            decode_chunks(PIPELINED.chunks(1)),
            whole,
            "a byte at a time"
        );
    }

    #[test]
    fn path_strips_scheme_authority_and_query() {
        let mut request = Request::new("SETUP", "rtsp://[fe80::1%wlan0]:7000/12345", "RTSP/1.0");
        assert_eq!(request.path(), "/12345");
        request.uri = "rtsp://10.0.0.1:7000".into();
        assert_eq!(request.path(), "/");
        request.uri = "/ctrl-int/1/connect?x=1".into();
        assert_eq!(request.path(), "/ctrl-int/1/connect");
    }

    #[test]
    fn response_round_trips_with_cseq_echo() {
        let request = Request::new("GET", "/info", "RTSP/1.0");
        let mut request = request;
        request.headers.set("CSeq", "7");
        let response = Response::to(&request, 200).with_body(CONTENT_TYPE_PLIST, &b"bplist00"[..]);
        let wire = response.encode();
        let text = String::from_utf8_lossy(&wire);
        assert!(text.starts_with("RTSP/1.0 200 OK\r\n"));
        assert!(text.contains("CSeq: 7\r\n"));
        assert!(text.contains("Content-Length: 8\r\n"));
        let mut decoder = Decoder::new();
        decoder.extend(&wire);
        let Some(Message::Response(decoded)) = decoder.next_message().unwrap() else {
            panic!("response expected")
        };
        assert_eq!(decoded.status, 200);
        assert_eq!(decoded.headers.get("cseq"), Some("7"));
        assert_eq!(decoded.headers.get("content-length"), Some("8"));
        assert_eq!(decoded.body, response.body);
    }

    #[test]
    fn request_encodes_content_length() {
        let request = Request::new("POST", "/command", "RTSP/1.0")
            .with_body(CONTENT_TYPE_PLIST, vec![1, 2, 3]);
        let wire = request.encode();
        let mut decoder = Decoder::new();
        decoder.extend(&wire);
        let Some(Message::Request(decoded)) = decoder.next_message().unwrap() else {
            panic!("request expected")
        };
        assert_eq!(decoded.headers.get("content-length"), Some("3"));
        assert_eq!(decoded.body.as_ref(), [1, 2, 3]);
    }

    #[test]
    fn rejects_malformed_input() {
        for wire in [
            &b"GARBAGE\r\n\r\n"[..],
            b"GET /info RTSP/1.0\r\nNoColon\r\n\r\n",
            b"GET /info RTSP/1.0\r\nContent-Length: x\r\n\r\n",
            b"RTSP/1.0 abc OK\r\n\r\n",
        ] {
            let mut decoder = Decoder::new();
            decoder.extend(wire);
            assert!(
                decoder.next_message().is_err(),
                "{}",
                String::from_utf8_lossy(wire)
            );
        }
        let mut decoder = Decoder::new();
        decoder.extend(b"GET /info RTSP/1.0\r\nContent-Length: 99999999999\r\n\r\n");
        assert_eq!(decoder.next_message(), Err(ParseError::TooLarge));
    }

    /// A message is looked at once, however its bytes arrive: the header block is not
    /// searched again from its start for each byte of it, nor parsed again for each read of
    /// the body. Done again for every read, a peer trickling bytes kept a core busy.
    #[test]
    fn a_message_in_small_reads_is_decoded_in_linear_time() {
        let body_len = 256 * 1024;
        let mut wire =
            format!("POST /command RTSP/1.0\r\nContent-Length: {body_len}\r\n").into_bytes();
        // A header block at the limit, of many short lines.
        while wire.len() + 6 <= MAX_HEADER_LEN {
            wire.extend(b"X: y\r\n");
        }
        let head_len = wire.len();
        wire.extend(b"\r\n");
        wire.resize(wire.len() + body_len, 0xA5);
        let mut decoder = Decoder::new();
        let mut messages = Vec::new();
        let started = std::time::Instant::now();
        // The header block a byte at a time, the body 64 bytes at a time.
        let (head, body) = wire.split_at(head_len);
        for chunk in head.chunks(1).chain(body.chunks(64)) {
            decoder.extend(chunk);
            while let Some(message) = decoder.next_message().unwrap() {
                messages.push(message);
            }
        }
        let elapsed = started.elapsed();
        assert_eq!(messages.len(), 1);
        let Message::Request(request) = &messages[0] else {
            panic!("request expected")
        };
        assert_eq!(request.body.len(), body_len);
        assert_eq!(decoder.buffered(), 0);
        // Linear: a few milliseconds. Searched and parsed again on each read: many seconds.
        assert!(
            elapsed < std::time::Duration::from_secs(1),
            "took {elapsed:?}"
        );
    }

    #[test]
    fn a_lower_body_limit_refuses_larger_bodies() {
        let mut decoder = Decoder::new();
        decoder.set_max_body_len(4);
        decoder.extend(b"POST /a RTSP/1.0\r\nContent-Length: 4\r\n\r\nabcd");
        assert!(matches!(
            decoder.next_message(),
            Ok(Some(Message::Request(_)))
        ));
        decoder.extend(b"POST /b RTSP/1.0\r\nContent-Length: 5\r\n\r\n");
        assert_eq!(decoder.next_message(), Err(ParseError::TooLarge));
        // Lowered after a header block has come, the limit holds for its body too.
        let mut decoder = Decoder::new();
        decoder.extend(b"POST /c RTSP/1.0\r\nContent-Length: 5\r\n\r\nab");
        assert_eq!(decoder.next_message(), Ok(None));
        decoder.set_max_body_len(4);
        assert_eq!(decoder.next_message(), Err(ParseError::TooLarge));
    }

    #[test]
    fn header_limit_holds_however_the_block_arrives() {
        // A header block of `len` bytes, its blank line after.
        let block = |len: usize| {
            let mut wire = b"GET /info RTSP/1.0\r\nX-Pad: ".to_vec();
            wire.resize(len, b'a');
            wire.extend(b"\r\n\r\n");
            wire
        };
        let mut decoder = Decoder::new();
        decoder.extend(&block(MAX_HEADER_LEN + 1));
        assert!(matches!(decoder.next_message(), Err(ParseError::TooLarge)));
        let mut decoder = Decoder::new();
        decoder.extend(&block(MAX_HEADER_LEN));
        assert!(matches!(
            decoder.next_message(),
            Ok(Some(Message::Request(_)))
        ));
        // The same when the blank line is split across reads.
        for split in 1..=4 {
            let wire = block(MAX_HEADER_LEN);
            let (head, tail) = wire.split_at(wire.len() - split);
            let mut decoder = Decoder::new();
            decoder.extend(head);
            assert_eq!(
                decoder.next_message(),
                Ok(None),
                "split {split} from the end"
            );
            decoder.extend(tail);
            assert!(matches!(
                decoder.next_message(),
                Ok(Some(Message::Request(_)))
            ));
            let wire = block(MAX_HEADER_LEN + 1);
            let mut decoder = Decoder::new();
            decoder.extend(&wire[..wire.len() - split]);
            let early = decoder.next_message();
            decoder.extend(&wire[wire.len() - split..]);
            assert!(
                early.is_err() || decoder.next_message().is_err(),
                "one byte over, split {split} from the end"
            );
        }
    }
}
