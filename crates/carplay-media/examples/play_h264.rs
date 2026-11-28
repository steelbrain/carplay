//! Plays an H.264 (or HEVC) file through `run_ui`, the same path the CarPlay screen stream
//! takes, and prints the touch and key events the window produces.
//!
//! ```text
//! cargo run -p carplay-media --example play_h264 -- clip.h264
//! cargo run -p carplay-media --example play_h264 -- clip.hevc --hevc --fps 60 --loop
//! cargo run -p carplay-media --example play_h264 -- stream.bin --config stream.avcc
//! ```
//!
//! Input is an Annex-B elementary stream (what `ffmpeg -f h264` / `-f hevc` writes), or with
//! `--config FILE` a stream of NAL units with big-endian length prefixes ("AVCC" framing)
//! plus its `avcC`/`hvcC` record. Options:
//!
//! - `--hevc`: the input is HEVC (default H.264; `.hevc`, `.h265` and `.265` files imply it)
//! - `--fps N`: playback rate (default 30)
//! - `--size WxH`: CarPlay screen size (default: the video's size)
//! - `--fullscreen`, `--loop`, `--quit-at-end`
//!
//! The usual SDL variables pick the backend, e.g. `SDL_VIDEODRIVER=kmsdrm` on a console,
//! `SDL_VIDEODRIVER=x11` or `wayland` on a desktop. Set `RUST_LOG=debug` for decoder logs.

#[cfg(not(target_os = "linux"))]
fn main() {
    eprintln!("play_h264 needs the Linux SDL/libavcodec backend");
}

#[cfg(target_os = "linux")]
fn main() -> std::process::ExitCode {
    match linux::run() {
        Ok(()) => std::process::ExitCode::SUCCESS,
        Err(err) => {
            eprintln!("play_h264: {err}");
            std::process::ExitCode::FAILURE
        }
    }
}

#[cfg(target_os = "linux")]
mod linux {
    use std::path::PathBuf;
    use std::sync::mpsc;
    use std::thread;
    use std::time::{Duration, Instant};

    use bytes::Bytes;
    use carplay_media::{UiCommand, UiConfig, UiEvent, VideoCodec, VideoDecoder, h264, hevc, nal};

    struct Args {
        input: PathBuf,
        config: Option<PathBuf>,
        codec: VideoCodec,
        fps: f64,
        size: Option<(u32, u32)>,
        fullscreen: bool,
        looping: bool,
        quit_at_end: bool,
    }

    fn parse_args() -> Result<Args, String> {
        let mut args = std::env::args().skip(1);
        let mut input = None;
        let mut config = None;
        let mut hevc_flag = false;
        let mut fps = 30.0;
        let mut size = None;
        let (mut fullscreen, mut looping, mut quit_at_end) = (false, false, false);
        while let Some(arg) = args.next() {
            match arg.as_str() {
                "--hevc" => hevc_flag = true,
                "--fullscreen" => fullscreen = true,
                "--loop" => looping = true,
                "--quit-at-end" => quit_at_end = true,
                "--config" => config = Some(PathBuf::from(args.next().ok_or("--config FILE")?)),
                "--fps" => {
                    fps = args
                        .next()
                        .and_then(|v| v.parse::<f64>().ok())
                        .filter(|v| *v > 0.0 && *v <= 240.0)
                        .ok_or("--fps N (1-240)")?;
                }
                "--size" => {
                    let value = args.next().ok_or("--size WxH")?;
                    let (w, h) = value.split_once('x').ok_or("--size WxH")?;
                    size = Some((
                        w.parse().map_err(|_| "--size WxH")?,
                        h.parse().map_err(|_| "--size WxH")?,
                    ));
                }
                "-h" | "--help" => {
                    return Err("usage: play_h264 FILE [--hevc] [--config FILE] [--fps N] \
                                [--size WxH] [--fullscreen] [--loop] [--quit-at-end]"
                        .to_owned());
                }
                other if input.is_none() && !other.starts_with("--") => {
                    input = Some(PathBuf::from(other));
                }
                other => return Err(format!("unexpected argument {other}")),
            }
        }
        let input = input.ok_or("missing input file (try --help)")?;
        let by_extension = input
            .extension()
            .and_then(|e| e.to_str())
            .is_some_and(|e| matches!(e, "hevc" | "h265" | "265"));
        let codec = if hevc_flag || by_extension {
            VideoCodec::Hevc
        } else {
            VideoCodec::H264
        };
        Ok(Args {
            input,
            config,
            codec,
            fps,
            size,
            fullscreen,
            looping,
            quit_at_end,
        })
    }

    /// The configuration record and access units, as the CarPlay session would send them.
    fn load(args: &Args) -> Result<(Vec<u8>, Vec<Vec<u8>>), String> {
        let data = std::fs::read(&args.input)
            .map_err(|e| format!("read {}: {e}", args.input.display()))?;
        if let Some(path) = &args.config {
            let config =
                std::fs::read(path).map_err(|e| format!("read {}: {e}", path.display()))?;
            let length_size = args
                .codec
                .nal_length_size(&config)
                .map_err(|e| e.to_string())?;
            let nals = nal::length_prefixed(&data, length_size)
                .collect::<Result<Vec<_>, _>>()
                .map_err(|e| e.to_string())?;
            let units = match args.codec {
                VideoCodec::H264 => h264::group_access_units(nals),
                VideoCodec::Hevc => hevc::group_access_units(nals),
            };
            return Ok((
                config,
                units.into_iter().map(nal::to_length_prefixed).collect(),
            ));
        }
        if !(data.starts_with(&[0, 0, 1]) || data.starts_with(&[0, 0, 0, 1])) {
            return Err("input has no Annex-B start code; pass --config for AVCC input".to_owned());
        }
        let stream = match args.codec {
            VideoCodec::H264 => h264::annexb_to_avcc(&data),
            VideoCodec::Hevc => hevc::annexb_to_hvcc(&data),
        }
        .map_err(|e| e.to_string())?;
        Ok((stream.config, stream.access_units))
    }

    /// The home screen with one line of status.
    fn status(text: String) -> UiCommand {
        UiCommand::Home(Box::new(carplay_ui::HomeModel {
            connection: carplay_ui::Connection::Starting(carplay_ui::Text::plain(text)),
            ..carplay_ui::HomeModel::default()
        }))
    }

    /// Decodes until the first picture to learn the video size.
    fn video_size(
        codec: VideoCodec,
        config: &[u8],
        units: &[Vec<u8>],
    ) -> Result<(u32, u32), String> {
        let mut decoder = VideoDecoder::new(codec, config).map_err(|e| e.to_string())?;
        for unit in units {
            if let Ok(Some(picture)) = decoder.decode(unit) {
                return Ok((picture.width, picture.height));
            }
        }
        Err("no picture decoded from the input".to_owned())
    }

    pub fn run() -> Result<(), String> {
        tracing_subscriber::fmt()
            .with_env_filter(
                tracing_subscriber::EnvFilter::try_from_default_env()
                    .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("info")),
            )
            .init();
        let args = parse_args()?;
        let (config, units) = load(&args)?;
        let (width, height) = match args.size {
            Some(size) => size,
            None => video_size(args.codec, &config, &units)?,
        };
        println!(
            "{}: {:?}, {} access units, screen {width}x{height}",
            args.input.display(),
            args.codec,
            units.len()
        );

        let (commands, command_rx) = mpsc::channel();
        let (event_tx, mut events) = tokio::sync::mpsc::unbounded_channel();

        // Print what the UI reports, as the CarPlay session would forward it.
        let printer = thread::spawn(move || {
            while let Some(event) = events.blocking_recv() {
                match event {
                    UiEvent::Touch(t) => println!(
                        "touch finger={} x={} y={} {}",
                        t.finger,
                        t.x,
                        t.y,
                        if t.down { "down" } else { "up" }
                    ),
                    UiEvent::Key(key) => println!("key {key:?}"),
                    UiEvent::Quit => println!("window closed"),
                    other => println!("{other:?}"),
                }
            }
        });

        let name = args.input.display().to_string();
        let (codec, fps, looping, quit_at_end) =
            (args.codec, args.fps, args.looping, args.quit_at_end);
        let feeder = thread::spawn(move || {
            let send = |command| commands.send(command).is_ok();
            if !send(status(format!("play_h264: {name}"))) {
                return;
            }
            thread::sleep(Duration::from_secs(1));
            let interval = Duration::from_secs_f64(1.0 / fps);
            loop {
                if !send(UiCommand::VideoConfig {
                    codec,
                    config: Bytes::from(config.clone()),
                }) {
                    return;
                }
                let mut next = Instant::now();
                for unit in &units {
                    if !send(UiCommand::VideoFrame {
                        data: Bytes::from(unit.clone()),
                    }) {
                        return;
                    }
                    next += interval;
                    thread::sleep(next.saturating_duration_since(Instant::now()));
                }
                if !looping {
                    break;
                }
            }
            let _ = send(UiCommand::EndVideo {
                keep_last_frame: true,
            });
            if quit_at_end {
                thread::sleep(Duration::from_millis(500));
                let _ = send(UiCommand::Quit);
            } else {
                // Keep the channel open so the window stays up until it is closed.
                while send(status("End of stream".to_owned())) {
                    thread::sleep(Duration::from_secs(1));
                }
            }
        });

        let cfg = UiConfig {
            width,
            height,
            fullscreen: args.fullscreen,
            borderless: false,
            title: "play_h264".to_owned(),
        };
        let result = carplay_media::run_ui(cfg, command_rx, event_tx);
        let _ = feeder.join();
        let _ = printer.join();
        result.map_err(|e| e.to_string())
    }
}
