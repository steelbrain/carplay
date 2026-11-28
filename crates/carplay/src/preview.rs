//! `--preview ADDR`: a live, interactive view of the CarPlay screen in a web browser, for
//! driving a receiver that has no screen nearby (a test rig, a headless install).
//!
//! The screen stream is decoded a second time on its own thread; the newest picture is
//! JPEG-encoded at most [`MAX_FPS`] times a second and served as an MJPEG stream at
//! `/stream`, with a page that shows it at `/`. Taps, drags and two-finger gestures on the
//! page, and its buttons and keys, are posted to `/input` and reach the phone as
//! touchscreen and button reports, the same as input from the window. The page also shows
//! what the phone reports besides video ([`Metadata`]): `/events` streams the metadata
//! document as server-sent events, `/metadata.json` returns it once, and `/artwork` serves
//! the current album artwork.
//!
//! There is no authentication: bind it to localhost and reach it through an SSH tunnel.
//! `/input` only accepts requests that carry the `X-Preview-Input` header and whose `Host`
//! is an IP address or `localhost`. Other web pages open in the same browser therefore
//! cannot send input: the header forces a CORS preflight, which this server does not
//! answer, and a DNS-rebound name fails the `Host` check.

use std::net::{IpAddr, SocketAddr};
use std::sync::Arc;
use std::sync::mpsc as std_mpsc;
use std::time::{Duration, Instant};

use anyhow::{Context as _, Result};
use bytes::Bytes;
use carplay_airplay::hid;
use carplay_media::{
    ColorSpace, Key, PixelFormat, TouchEvent, UiEvent, VideoCodec, VideoFrameView,
};
use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::{mpsc, watch};
use tracing::{debug, info, trace, warn};

use carplay_metadata::metadata::Metadata;

/// Most pictures encoded per second.
const MAX_FPS: u32 = 30;
/// JPEG quality, 1 to 100.
const QUALITY: u8 = 75;
/// `/input` coordinates are fractions of the picture in units of 1/10000.
const COORDINATE_SCALE: u32 = 10_000;
/// Header every `/input` request must carry (compared case-insensitively).
const INPUT_HEADER: &str = "X-Preview-Input";
/// Longest request head accepted.
const MAX_HEAD: usize = 8 * 1024;
/// Comment line sent on an idle `/events` stream so proxies and tunnels keep it open.
const EVENTS_KEEPALIVE: Duration = Duration::from_secs(15);

/// What the preview is fed.
#[derive(Debug)]
pub enum PreviewInput {
    /// A new decoder configuration.
    Config {
        /// Codec.
        codec: VideoCodec,
        /// `avcC` / `hvcC`.
        record: Bytes,
    },
    /// One access unit.
    Frame(Bytes),
    /// The video stopped.
    Stop,
}

/// Where input from the page goes.
#[derive(Debug, Clone)]
pub struct InputSink {
    /// The receiver's UI event channel (the one the window feeds).
    pub events: mpsc::UnboundedSender<UiEvent>,
    /// Screen width in pixels, as advertised to the phone, until
    /// [`Preview::set_screen_size`].
    pub width: u16,
    /// Screen height in pixels.
    pub height: u16,
}

/// Feeds the preview; cheap to clone.
#[derive(Clone)]
pub struct Preview {
    input: std_mpsc::Sender<PreviewInput>,
    shared: Arc<Shared>,
}

impl std::fmt::Debug for Preview {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Preview").finish_non_exhaustive()
    }
}

impl Preview {
    /// Starts the decoder thread and the HTTP server on `addr`; input from the page goes to
    /// `sink`, and the page shows `metadata`.
    pub async fn start(addr: SocketAddr, sink: InputSink, metadata: Metadata) -> Result<Self> {
        let listener = TcpListener::bind(addr)
            .await
            .with_context(|| format!("preview: listening on {addr}"))?;
        let (input, rx) = std_mpsc::channel();
        let (pictures, latest) = watch::channel::<Option<Bytes>>(None);
        std::thread::Builder::new()
            .name("preview".into())
            .spawn(move || decode_loop(&rx, &pictures))
            .context("preview: starting the decoder thread")?;
        let shared = Arc::new(Shared::new(sink, metadata));
        tokio::spawn(serve(listener, latest, shared.clone()));
        info!("preview at http://{addr}/");
        Ok(Self { input, shared })
    }

    /// The screen size advertised to the phone changed (on the settings page): taps on
    /// the page map onto it from now on, and the page loads with it.
    pub fn set_screen_size(&self, width: u16, height: u16) {
        self.shared.set_size(width, height);
    }

    /// Sends input; dropped silently once the decoder thread is gone.
    pub fn send(&self, input: PreviewInput) {
        let _ = self.input.send(input);
    }
}

fn decode_loop(rx: &std_mpsc::Receiver<PreviewInput>, pictures: &watch::Sender<Option<Bytes>>) {
    let mut decoder: Option<carplay_media::VideoDecoder> = None;
    let gap = Duration::from_secs(1) / MAX_FPS;
    let mut last_encoded: Option<Instant> = None;
    // A picture that came too soon after the last one encoded. It is encoded once the gap
    // has passed unless a newer one replaces it, so the view never rests on a stale picture
    // (the phone sends nothing while the screen is still).
    let mut pending: Option<OwnedFrame> = None;
    let mut failures: u64 = 0;
    loop {
        let wait = pending
            .is_some()
            .then(|| last_encoded.map_or(Duration::ZERO, |t| gap.saturating_sub(t.elapsed())));
        let input = match wait {
            Some(wait) => match rx.recv_timeout(wait) {
                Ok(input) => input,
                Err(std_mpsc::RecvTimeoutError::Timeout) => {
                    if let Some(frame) = pending.take() {
                        publish(&frame.view(), pictures);
                        last_encoded = Some(Instant::now());
                    }
                    continue;
                }
                Err(std_mpsc::RecvTimeoutError::Disconnected) => return,
            },
            None => match rx.recv() {
                Ok(input) => input,
                Err(_) => return,
            },
        };
        match input {
            PreviewInput::Config { codec, record } => {
                pending = None;
                decoder = match carplay_media::VideoDecoder::new(codec, &record) {
                    Ok(decoder) => Some(decoder),
                    Err(err) => {
                        warn!(%err, "preview: cannot open a decoder");
                        None
                    }
                };
            }
            PreviewInput::Frame(data) => {
                let Some(decoder) = decoder.as_mut() else {
                    continue;
                };
                match decoder.decode(&data) {
                    Ok(Some(frame)) => {
                        if last_encoded.is_none_or(|t| t.elapsed() >= gap) {
                            publish(&frame, pictures);
                            last_encoded = Some(Instant::now());
                            pending = None;
                        } else {
                            pending = Some(OwnedFrame::copy(&frame));
                        }
                    }
                    Ok(None) => {}
                    Err(err) => {
                        failures += 1;
                        if failures.is_power_of_two() {
                            debug!(%err, failures, "preview: decode error");
                        }
                    }
                }
            }
            PreviewInput::Stop => {
                decoder = None;
                pending = None;
                let _ = pictures.send(None);
            }
        }
    }
}

fn publish(frame: &VideoFrameView<'_>, pictures: &watch::Sender<Option<Bytes>>) {
    match encode_jpeg(frame) {
        Ok(jpeg) => {
            let _ = pictures.send(Some(Bytes::from(jpeg)));
        }
        Err(err) => debug!(%err, "preview: JPEG encoding failed"),
    }
}

/// A decoded picture copied out of the decoder.
struct OwnedFrame {
    width: u32,
    height: u32,
    format: PixelFormat,
    full_range: bool,
    color_space: ColorSpace,
    planes: [Vec<u8>; 3],
    strides: [usize; 3],
}

impl OwnedFrame {
    fn copy(frame: &VideoFrameView<'_>) -> Self {
        Self {
            width: frame.width,
            height: frame.height,
            format: frame.format,
            full_range: frame.full_range,
            color_space: frame.color_space,
            planes: frame.planes.map(<[u8]>::to_vec),
            strides: frame.strides,
        }
    }

    fn view(&self) -> VideoFrameView<'_> {
        VideoFrameView {
            width: self.width,
            height: self.height,
            format: self.format,
            full_range: self.full_range,
            color_space: self.color_space,
            planes: [&self.planes[0], &self.planes[1], &self.planes[2]],
            strides: self.strides,
        }
    }
}

/// Encodes a decoded picture as a JPEG. JPEG stores full-range YCbCr, so the samples are
/// copied across (expanded from limited range when needed) with no RGB step.
fn encode_jpeg(frame: &VideoFrameView<'_>) -> Result<Vec<u8>> {
    let width = u16::try_from(frame.width).context("picture too wide")?;
    let height = u16::try_from(frame.height).context("picture too tall")?;
    let (w, h) = (usize::from(width), usize::from(height));
    let expand_luma = |y: u8| -> u8 {
        if frame.full_range {
            y
        } else {
            u8::try_from((i32::from(y) - 16).clamp(0, 219) * 255 / 219).unwrap_or(u8::MAX)
        }
    };
    let expand_chroma = |c: u8| -> u8 {
        if frame.full_range {
            c
        } else {
            u8::try_from(((i32::from(c) - 128) * 255 / 224 + 128).clamp(0, 255)).unwrap_or(128)
        }
    };
    let mut ycbcr = Vec::with_capacity(w * h * 3);
    for row in 0..h {
        let luma = frame.planes[0]
            .get(row * frame.strides[0]..)
            .context("short luma plane")?;
        let chroma_row = row / 2;
        for col in 0..w {
            let y = *luma.get(col).context("short luma row")?;
            let (cb, cr) = match frame.format {
                PixelFormat::Yuv420p => (
                    frame.planes[1]
                        .get(chroma_row * frame.strides[1] + col / 2)
                        .copied(),
                    frame.planes[2]
                        .get(chroma_row * frame.strides[2] + col / 2)
                        .copied(),
                ),
                PixelFormat::Nv12 => {
                    let at = chroma_row * frame.strides[1] + (col / 2) * 2;
                    (
                        frame.planes[1].get(at).copied(),
                        frame.planes[1].get(at + 1).copied(),
                    )
                }
            };
            ycbcr.extend_from_slice(&[
                expand_luma(y),
                expand_chroma(cb.unwrap_or(128)),
                expand_chroma(cr.unwrap_or(128)),
            ]);
        }
    }
    let mut out = Vec::with_capacity(w * h / 4);
    jpeg_encoder::Encoder::new(&mut out, QUALITY)
        .encode(&ycbcr, width, height, jpeg_encoder::ColorType::Ycbcr)
        .context("JPEG encoder")?;
    Ok(out)
}

/// State shared by every HTTP connection.
struct Shared {
    events: mpsc::UnboundedSender<UiEvent>,
    /// The screen size advertised to the phone: width, height.
    size: std::sync::Mutex<(u16, u16)>,
    metadata: Metadata,
}

impl Shared {
    fn new(sink: InputSink, metadata: Metadata) -> Self {
        Self {
            events: sink.events,
            size: std::sync::Mutex::new((sink.width, sink.height)),
            metadata,
        }
    }

    fn size(&self) -> (u16, u16) {
        *self
            .size
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    fn set_size(&self, width: u16, height: u16) {
        *self
            .size
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = (width, height);
    }

    /// Handles `POST /input`; returns the status line and a short plain-text body.
    fn input(&self, request: &Request<'_>) -> (&'static str, &'static str) {
        if !request.input_header || !request.host.is_some_and(host_is_address) {
            return (
                "403 Forbidden",
                "input needs the X-Preview-Input header and a Host that is an IP address or localhost",
            );
        }
        let (width, height) = self.size();
        match parse_input(request.query, width, height) {
            Ok(event) => {
                if request.query.contains("touch=move") {
                    trace!(?event, "preview input");
                } else {
                    debug!(?event, "preview input");
                }
                if self.events.send(event).is_err() {
                    return ("503 Service Unavailable", "the receiver is stopping");
                }
                ("200 OK", "")
            }
            Err(reason) => ("400 Bad Request", reason),
        }
    }
}

async fn serve(listener: TcpListener, latest: watch::Receiver<Option<Bytes>>, shared: Arc<Shared>) {
    loop {
        match listener.accept().await {
            Ok((stream, _)) => {
                tokio::spawn(handle(stream, latest.clone(), shared.clone()));
            }
            Err(err) => {
                debug!(%err, "preview accept");
                tokio::time::sleep(Duration::from_millis(100)).await;
            }
        }
    }
}

/// The parts of an HTTP request head this server looks at.
#[derive(Debug, PartialEq, Eq)]
struct Request<'a> {
    method: &'a str,
    path: &'a str,
    query: &'a str,
    host: Option<&'a str>,
    input_header: bool,
}

fn parse_request(head: &str) -> Request<'_> {
    let mut lines = head.split("\r\n");
    let mut first = lines.next().unwrap_or_default().split_whitespace();
    let method = first.next().unwrap_or_default();
    let target = first.next().unwrap_or("/");
    let (path, query) = target.split_once('?').unwrap_or((target, ""));
    let mut host = None;
    let mut input_header = false;
    for line in lines {
        let Some((name, value)) = line.split_once(':') else {
            continue;
        };
        let name = name.trim();
        if name.eq_ignore_ascii_case("host") {
            host = Some(value.trim());
        } else if name.eq_ignore_ascii_case(INPUT_HEADER) {
            input_header = true;
        }
    }
    Request {
        method,
        path,
        query,
        host,
        input_header,
    }
}

/// Whether a `Host` header names this machine by address (`127.0.0.1:8090`, `[::1]:8090`)
/// or as `localhost`, rather than by a DNS name that could have been rebound to it.
fn host_is_address(host: &str) -> bool {
    let name = match host.strip_prefix('[') {
        Some(rest) => rest.split_once(']').map_or(rest, |(address, _)| address),
        None => host.rsplit_once(':').map_or(host, |(name, _)| name),
    };
    name.eq_ignore_ascii_case("localhost") || name.parse::<IpAddr>().is_ok()
}

/// Parses an `/input` query: `key=home|back|siri|playpause|next|previous`, or
/// `touch=down|move|up&finger=0|1&x=X&y=Y` with X and Y in `0..=10000` across the picture.
fn parse_input(query: &str, width: u16, height: u16) -> Result<UiEvent, &'static str> {
    let (mut touch, mut key, mut finger, mut x, mut y) = (None, None, 0u8, None, None);
    for pair in query.split('&').filter(|pair| !pair.is_empty()) {
        let (name, value) = pair.split_once('=').unwrap_or((pair, ""));
        match name {
            "touch" => touch = Some(value),
            "key" => key = Some(value),
            "finger" => finger = value.parse().map_err(|_| "bad finger")?,
            "x" => x = Some(value.parse::<u32>().map_err(|_| "bad x")?),
            "y" => y = Some(value.parse::<u32>().map_err(|_| "bad y")?),
            _ => {}
        }
    }
    if let Some(key) = key {
        return Ok(UiEvent::Key(match key {
            "home" => Key::Home,
            "back" => Key::Back,
            "siri" => Key::Siri,
            "playpause" => Key::PlayPause,
            "next" => Key::NextTrack,
            "previous" => Key::PreviousTrack,
            _ => return Err("unknown key"),
        }));
    }
    let down = match touch.ok_or("needs touch or key")? {
        "down" | "move" => true,
        "up" => false,
        _ => return Err("unknown touch phase"),
    };
    if usize::from(finger) >= hid::MAX_FINGERS {
        return Err("finger out of range");
    }
    Ok(UiEvent::Touch(TouchEvent {
        finger,
        x: to_pixels(x.ok_or("missing x")?, width),
        y: to_pixels(y.ok_or("missing y")?, height),
        down,
    }))
}

/// Maps a fraction in 1/10000 units onto `0..size`, rounding to the nearest pixel.
fn to_pixels(fraction: u32, size: u16) -> u16 {
    let last = u32::from(size.saturating_sub(1));
    let pixels = (fraction.min(COORDINATE_SCALE) * last + COORDINATE_SCALE / 2) / COORDINATE_SCALE;
    u16::try_from(pixels).unwrap_or(u16::MAX)
}

async fn read_head(stream: &mut TcpStream) -> Option<String> {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    let mut head = Vec::with_capacity(1024);
    let mut chunk = [0u8; 1024];
    loop {
        let n = tokio::time::timeout_at(deadline, stream.read(&mut chunk))
            .await
            .ok()?
            .ok()?;
        if n == 0 {
            return None;
        }
        head.extend_from_slice(&chunk[..n]);
        if let Some(end) = head.windows(4).position(|w| w == b"\r\n\r\n") {
            head.truncate(end);
            return String::from_utf8(head).ok();
        }
        if head.len() > MAX_HEAD {
            return None;
        }
    }
}

async fn handle(
    mut stream: TcpStream,
    mut latest: watch::Receiver<Option<Bytes>>,
    shared: Arc<Shared>,
) {
    let _ = stream.set_nodelay(true);
    let Some(head) = read_head(&mut stream).await else {
        return;
    };
    let request = parse_request(&head);
    let result = match (request.method, request.path) {
        ("GET", "/stream") => stream_mjpeg(&mut stream, &mut latest).await,
        ("GET", "/frame.jpg") => {
            let picture = latest.borrow().clone();
            match picture {
                Some(jpeg) => respond(&mut stream, "200 OK", "image/jpeg", &jpeg).await,
                None => respond(&mut stream, "404 Not Found", "text/plain", b"no video yet").await,
            }
        }
        ("GET", "/") => {
            respond(
                &mut stream,
                "200 OK",
                "text/html; charset=utf-8",
                {
                    let (width, height) = shared.size();
                    page(width, height)
                }
                .as_bytes(),
            )
            .await
        }
        ("GET", "/events") => stream_events(&mut stream, shared.metadata.subscribe()).await,
        ("GET", "/metadata.json") => {
            let document = shared.metadata.subscribe().borrow().clone();
            respond(
                &mut stream,
                "200 OK",
                "application/json",
                document.as_bytes(),
            )
            .await
        }
        ("GET", "/artwork") => {
            let artwork = shared.metadata.artwork().borrow().clone();
            match artwork {
                Some(art) => respond(&mut stream, "200 OK", art.content_type, &art.data).await,
                None => respond(&mut stream, "404 Not Found", "text/plain", b"no artwork").await,
            }
        }
        ("POST", "/input") => {
            let (status, body) = shared.input(&request);
            respond(
                &mut stream,
                status,
                "text/plain; charset=utf-8",
                body.as_bytes(),
            )
            .await
        }
        _ => respond(&mut stream, "404 Not Found", "text/plain", b"not found").await,
    };
    if let Err(err) = result {
        debug!(%err, "preview client");
    }
}

async fn respond(
    stream: &mut TcpStream,
    status: &str,
    content_type: &str,
    body: &[u8],
) -> std::io::Result<()> {
    let head = format!(
        "HTTP/1.1 {status}\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\n\
         Cache-Control: no-store\r\nConnection: close\r\n\r\n",
        body.len()
    );
    stream.write_all(head.as_bytes()).await?;
    stream.write_all(body).await
}

const BOUNDARY: &str = "carplayframe";

/// Sends the metadata document now and after every change, as server-sent events.
async fn stream_events(
    stream: &mut TcpStream,
    mut documents: watch::Receiver<Arc<str>>,
) -> std::io::Result<()> {
    stream
        .write_all(
            b"HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\n\
              Cache-Control: no-store\r\nConnection: close\r\n\r\n",
        )
        .await?;
    loop {
        let document = documents.borrow_and_update().clone();
        // Compact JSON has no newlines, so one `data:` line carries it.
        stream
            .write_all(format!("data: {document}\n\n").as_bytes())
            .await?;
        loop {
            tokio::select! {
                changed = documents.changed() => {
                    if changed.is_err() {
                        return Ok(());
                    }
                    break;
                }
                () = tokio::time::sleep(EVENTS_KEEPALIVE) => {
                    stream.write_all(b": keep-alive\n\n").await?;
                }
            }
        }
    }
}

async fn stream_mjpeg(
    stream: &mut TcpStream,
    latest: &mut watch::Receiver<Option<Bytes>>,
) -> std::io::Result<()> {
    // Each picture is followed at once by the next part's boundary and headers: Chrome shows
    // a part only when the next part's headers arrive (Firefox at its boundary), and the phone
    // sends nothing while its screen is still, so a new view would otherwise stay blank. The
    // parts carry no Content-Length, which is optional; the boundary ends each one.
    let head = format!(
        "HTTP/1.1 200 OK\r\nContent-Type: multipart/x-mixed-replace; boundary={BOUNDARY}\r\n\
         Cache-Control: no-store\r\nConnection: close\r\n\r\n{PART_HEAD}"
    );
    stream.write_all(head.as_bytes()).await?;
    loop {
        let picture = latest.borrow_and_update().clone();
        if let Some(jpeg) = picture {
            stream.write_all(&mjpeg_part(&jpeg)).await?;
        }
        if latest.changed().await.is_err() {
            return Ok(());
        }
    }
}

/// A part's boundary and headers, sent before its picture is known.
const PART_HEAD: &str = "--carplayframe\r\nContent-Type: image/jpeg\r\n\r\n";

/// One picture of the `/stream` body, followed by the next part's boundary and headers.
fn mjpeg_part(jpeg: &[u8]) -> Vec<u8> {
    let mut part = Vec::with_capacity(jpeg.len() + 2 + PART_HEAD.len());
    part.extend_from_slice(jpeg);
    part.extend_from_slice(b"\r\n");
    part.extend_from_slice(PART_HEAD.as_bytes());
    part
}

fn page(width: u16, height: u16) -> String {
    PAGE.replace("{{WIDTH}}", &width.to_string())
        .replace("{{HEIGHT}}", &height.to_string())
        .replace("{{FPS}}", &MAX_FPS.to_string())
}

/// The page; `{{WIDTH}}`, `{{HEIGHT}}` and `{{FPS}}` are filled in by [`page`].
const PAGE: &str = include_str!("preview.html");

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn each_picture_is_followed_by_the_next_parts_headers() {
        // Chrome shows a part once the next part's headers arrive; a still screen sends no
        // next picture, so they must follow each picture at once.
        assert!(PART_HEAD.starts_with(&format!("--{BOUNDARY}\r\n")));
        assert_eq!(
            mjpeg_part(b"JPEG"),
            b"JPEG\r\n--carplayframe\r\nContent-Type: image/jpeg\r\n\r\n"
        );
    }

    #[test]
    fn encodes_limited_range_yuv420p_as_jpeg() {
        let (w, h) = (16usize, 8usize);
        let luma = vec![126u8; w * h];
        let cb = vec![128u8; (w / 2) * (h / 2)];
        let cr = vec![200u8; (w / 2) * (h / 2)];
        let frame = VideoFrameView {
            width: 16,
            height: 8,
            format: PixelFormat::Yuv420p,
            full_range: false,
            color_space: ColorSpace::Bt709,
            planes: [&luma, &cb, &cr],
            strides: [w, w / 2, w / 2],
        };
        let jpeg = encode_jpeg(&frame).unwrap();
        assert_eq!(&jpeg[..2], &[0xFF, 0xD8], "SOI marker");
        assert_eq!(&jpeg[jpeg.len() - 2..], &[0xFF, 0xD9], "EOI marker");
        // A copy encodes the same picture.
        assert_eq!(encode_jpeg(&OwnedFrame::copy(&frame).view()).unwrap(), jpeg);
    }

    #[test]
    fn short_planes_are_an_error_not_a_panic() {
        let luma = vec![0u8; 10];
        let frame = VideoFrameView {
            width: 16,
            height: 8,
            format: PixelFormat::Nv12,
            full_range: true,
            color_space: ColorSpace::Unspecified,
            planes: [&luma, &[], &[]],
            strides: [16, 16, 0],
        };
        assert!(encode_jpeg(&frame).is_err());
    }

    #[test]
    fn touch_coordinates_map_onto_the_screen() {
        let touch = |query| match parse_input(query, 800, 480) {
            Ok(UiEvent::Touch(t)) => (t.finger, t.x, t.y, t.down),
            other => panic!("{query}: {other:?}"),
        };
        assert_eq!(touch("touch=down&finger=0&x=0&y=0"), (0, 0, 0, true));
        assert_eq!(
            touch("touch=move&finger=1&x=10000&y=10000"),
            (1, 799, 479, true)
        );
        assert_eq!(
            touch("touch=up&finger=0&x=5000&y=2500"),
            (0, 400, 120, false)
        );
        // Out-of-range fractions are clamped; a missing finger is finger 0.
        assert_eq!(touch("touch=down&x=99999&y=3"), (0, 799, 0, true));
        assert_eq!(
            parse_input("key=home", 800, 480),
            Ok(UiEvent::Key(Key::Home))
        );
        for bad in [
            "",
            "touch=hover&x=1&y=1",
            "touch=down&finger=2&x=1&y=1",
            "touch=down&x=-1&y=1",
            "touch=down&x=1",
            "key=eject",
        ] {
            assert!(parse_input(bad, 800, 480).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn requests_are_parsed_and_hosts_checked() {
        let request = parse_request(
            "POST /input?touch=down&x=1&y=2 HTTP/1.1\r\nHost: 127.0.0.1:8090\r\n\
             x-preview-input: 1\r\nContent-Length: 0",
        );
        assert_eq!(
            request,
            Request {
                method: "POST",
                path: "/input",
                query: "touch=down&x=1&y=2",
                host: Some("127.0.0.1:8090"),
                input_header: true,
            }
        );
        assert!(!parse_request("GET / HTTP/1.1\r\nHost: localhost:8090").input_header);
        for host in [
            "127.0.0.1:8090",
            "[::1]:8090",
            "localhost:8090",
            "LOCALHOST",
            "10.0.0.2",
        ] {
            assert!(host_is_address(host), "{host}");
        }
        for host in [
            "evil.example:8090",
            "evil.example",
            "127.0.0.1.nip.io:8090",
            "",
        ] {
            assert!(!host_is_address(host), "{host}");
        }
    }

    #[test]
    fn input_without_the_header_or_from_a_dns_name_is_refused() {
        let (events, mut received) = mpsc::unbounded_channel();
        let shared = Shared::new(
            InputSink {
                events,
                width: 800,
                height: 480,
            },
            Metadata::new(),
        );
        let request = |head| {
            let request = parse_request(head);
            shared.input(&request).0
        };
        assert_eq!(
            request("POST /input?key=home HTTP/1.1\r\nHost: 127.0.0.1:8090"),
            "403 Forbidden"
        );
        assert_eq!(
            request(
                "POST /input?key=home HTTP/1.1\r\nHost: rebound.example:8090\r\nX-Preview-Input: 1"
            ),
            "403 Forbidden"
        );
        assert!(received.try_recv().is_err());
        assert_eq!(
            request("POST /input?key=home HTTP/1.1\r\nHost: 127.0.0.1:8090\r\nX-Preview-Input: 1"),
            "200 OK"
        );
        assert_eq!(received.try_recv(), Ok(UiEvent::Key(Key::Home)));
    }

    #[test]
    fn taps_follow_a_new_screen_size() {
        let (events, mut received) = mpsc::unbounded_channel();
        let shared = Shared::new(
            InputSink {
                events,
                width: 800,
                height: 480,
            },
            Metadata::new(),
        );
        let corner = "POST /input?touch=down&finger=0&x=10000&y=10000 HTTP/1.1\r\nHost: \
                      127.0.0.1:8090\r\nX-Preview-Input: 1";
        let tap = |shared: &Shared| {
            assert_eq!(shared.input(&parse_request(corner)).0, "200 OK");
        };
        let at = |event: Result<UiEvent, _>| match event {
            Ok(UiEvent::Touch(touch)) => (touch.x, touch.y),
            other => panic!("{other:?}"),
        };
        tap(&shared);
        assert_eq!(at(received.try_recv()), (799, 479));
        // Saved on the settings page: the page's taps land on the new screen.
        shared.set_size(1280, 720);
        tap(&shared);
        assert_eq!(at(received.try_recv()), (1279, 719));
        let (width, height) = shared.size();
        assert!(page(width, height).contains("const W = 1280, H = 720;"));
    }
}
