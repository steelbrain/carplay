//! End-to-end tests of the SDL backends without a display or sound card: `run_ui` on SDL's
//! offscreen video driver with the software renderer (which writes every presented frame to
//! a BMP), and audio on SDL's dummy driver (for a playback device SDL loses, on its disk
//! driver writing into a pipe; for a capture device SDL loses, on its ALSA driver reading
//! through ALSA's `file` plugin, which writes what it captures to a file that takes nothing).
//!
//! The test binary runs itself again as a child process with the SDL driver environment
//! variables set (setting them in-process would be `unsafe`), so `run_ui` also gets the
//! child's main thread, as it requires; a second child runs the lost-device tests on the disk
//! driver, and a third the lost microphone on ALSA. `harness = false` in Cargo.toml.

#[cfg(not(target_os = "linux"))]
fn main() {
    println!("sdl_backends: skipped (the SDL backends are Linux-only)");
}

#[cfg(target_os = "linux")]
mod common;

#[cfg(target_os = "linux")]
fn main() -> std::process::ExitCode {
    linux::main()
}

#[cfg(target_os = "linux")]
mod linux {
    use std::io::Read;
    use std::path::{Path, PathBuf};
    use std::process::{Command, ExitCode};
    use std::sync::mpsc;
    use std::thread;
    use std::time::{Duration, Instant};

    use bytes::Bytes;
    use carplay_media::{
        AudioCodec, AudioFormat, AudioInput, AudioOutput, CaptureChunk, MediaError, PlayoutRange,
        TouchEvent, UiCommand, UiConfig, UiEvent, VideoCodec, db_to_gain, h264, hevc, run_ui,
    };
    use sdl2::event::Event;
    use sdl2::keyboard::{Keycode, Mod, Scancode};
    use sdl2::mouse::MouseButton;

    use crate::common::{Bmp, adts_frames, parse_bmp};

    const CHILD_ENV: &str = "CARPLAY_MEDIA_SDL_TEST_CHILD";
    /// Set for the child that plays into a device SDL loses.
    const LOST_ENV: &str = "CARPLAY_MEDIA_SDL_TEST_LOST_DEVICE";
    /// Set for the child that captures from a device SDL loses.
    const LOST_MIC_ENV: &str = "CARPLAY_MEDIA_SDL_TEST_LOST_MIC";
    /// ALSA's configuration for that child: the default device captures silence (`null`)
    /// through the `file` plugin, which also writes what it captures to `/dev/full`. The
    /// write fails once the plugin's buffer fills, and with it the capture, which SDL takes
    /// for a lost device.
    const ALSA_LOST_CAPTURE: &str = "pcm.!default {\n  type file\n  slave.pcm { type null }\n  \
        file \"/dev/full\"\n  format \"raw\"\n}\n";
    const H264_CLIP: &[u8] = include_bytes!("fixtures/testsrc2_256x144.h264");
    const HEVC_CLIP: &[u8] = include_bytes!("fixtures/testsrc2_256x144.hevc");
    const AAC_CLIP: &[u8] = include_bytes!("fixtures/sine1k_44100_stereo.aac");

    pub fn main() -> ExitCode {
        if std::env::var_os(LOST_ENV).is_some() || std::env::var_os(LOST_MIC_ENV).is_some() {
            let version = sdl2::version::version();
            if version.patch >= 50 {
                // sdl2-compat: SDL 3 moves a lost default device's audio to the next default
                // device by itself.
                println!("  SDL {version} is sdl2-compat over SDL 3; lost-device tests skipped");
            } else if std::env::var_os(LOST_ENV).is_some() {
                audio_output_reports_a_lost_device();
                audio_comes_back_after_an_outage();
                audio_comes_back_while_the_window_is_open();
                an_idle_lost_output_counts_as_lost();
            } else {
                microphone_reports_a_lost_device();
            }
            return ExitCode::SUCCESS;
        }
        if std::env::var_os(CHILD_ENV).is_some() {
            return child();
        }
        let dir = std::env::temp_dir().join(format!("carplay-media-sdl-{}", std::process::id()));
        if let Err(err) = std::fs::create_dir_all(&dir) {
            eprintln!("cannot create {}: {err}", dir.display());
            return ExitCode::FAILURE;
        }
        let exe = match std::env::current_exe() {
            Ok(exe) => exe,
            Err(err) => {
                eprintln!("current_exe: {err}");
                return ExitCode::FAILURE;
            }
        };
        let status = Command::new(&exe)
            .env(CHILD_ENV, &dir)
            // SDL2 and SDL3 spell the driver variables differently; set both.
            .env("SDL_VIDEODRIVER", "offscreen")
            .env("SDL_VIDEO_DRIVER", "offscreen")
            .env("SDL_AUDIODRIVER", "dummy")
            .env("SDL_AUDIO_DRIVER", "dummy")
            .env("SDL_RENDER_DRIVER", "software")
            // Present through the driver's framebuffer (not a GL texture) so frames are saved.
            .env("SDL_FRAMEBUFFER_ACCELERATION", "0")
            .env("SDL_VIDEO_OFFSCREEN_SAVE_FRAMES", "1")
            .current_dir(&dir)
            .status();
        if !matches!(status, Ok(s) if s.success()) {
            eprintln!(
                "sdl_backends: child failed ({status:?}); frames kept in {}",
                dir.display()
            );
            return ExitCode::FAILURE;
        }
        // SDL's disk audio driver writing into a pipe whose reader goes away.
        let fifo = dir.join("lost-device.fifo");
        let made = Command::new("mkfifo").arg(&fifo).status();
        if !matches!(made, Ok(s) if s.success()) {
            eprintln!("sdl_backends: mkfifo {} failed ({made:?})", fifo.display());
            return ExitCode::FAILURE;
        }
        // The microphone's input file, there only while the "sound server" is up.
        let input = dir.join("lost-device.in");
        let status = Command::new(&exe)
            .env(LOST_ENV, "1")
            .env("SDL_AUDIODRIVER", "disk")
            .env("SDL_AUDIO_DRIVER", "disk")
            .env("SDL_DISKAUDIOFILE", &fifo)
            .env("SDL_AUDIO_DISK_OUTPUT_FILE", &fifo)
            .env("SDL_DISKAUDIOFILEIN", &input)
            .env("SDL_AUDIO_DISK_INPUT_FILE", &input)
            .env("SDL_VIDEODRIVER", "offscreen")
            .env("SDL_VIDEO_DRIVER", "offscreen")
            .env("SDL_RENDER_DRIVER", "software")
            .current_dir(&dir)
            .status();
        if !matches!(status, Ok(s) if s.success()) {
            eprintln!("sdl_backends: lost-device child failed ({status:?})");
            let _ = std::fs::remove_dir_all(&dir);
            return ExitCode::FAILURE;
        }
        let conf = dir.join("asound.conf");
        if let Err(err) = std::fs::write(&conf, ALSA_LOST_CAPTURE) {
            eprintln!("cannot write {}: {err}", conf.display());
            return ExitCode::FAILURE;
        }
        let status = Command::new(&exe)
            .env(LOST_MIC_ENV, "1")
            .env("SDL_AUDIODRIVER", "alsa")
            .env("SDL_AUDIO_DRIVER", "alsa")
            .env("ALSA_CONFIG_PATH", &conf)
            .current_dir(&dir)
            .status();
        let _ = std::fs::remove_dir_all(&dir);
        if matches!(status, Ok(s) if s.success()) {
            println!("sdl_backends: ok");
            ExitCode::SUCCESS
        } else {
            eprintln!("sdl_backends: lost-microphone child failed ({status:?})");
            ExitCode::FAILURE
        }
    }

    fn child() -> ExitCode {
        let tests: [(&str, fn()); 8] = [
            ("audio_outputs_mix_and_ramp", audio_outputs_mix_and_ramp),
            ("audio_cushion_and_drift_cap", audio_cushion_and_drift_cap),
            ("microphone_chunks", microphone_chunks),
            ("ui_renders_home_and_video", ui_renders_home_and_video),
            (
                "ui_lifts_held_touches_when_video_goes",
                ui_lifts_held_touches_when_video_goes,
            ),
            (
                "ui_home_lets_go_of_keys_released_on_carplay",
                ui_home_lets_go_of_keys_released_on_carplay,
            ),
            ("microphone_ends_with_sdl", microphone_ends_with_sdl),
            (
                "ui_closes_while_the_app_is_still_busy",
                ui_closes_while_the_app_is_still_busy,
            ),
        ];
        for (name, test) in tests {
            println!("test {name} ...");
            test();
            println!("test {name} ... ok");
        }
        ExitCode::SUCCESS
    }

    fn aac_format() -> AudioFormat {
        AudioFormat {
            codec: AudioCodec::AacLc,
            sample_rate: 44_100,
            channels: 2,
            frames_per_packet: 1024,
        }
    }

    fn assert_send<T: Send>(_: &T) {}

    fn pcm_format() -> AudioFormat {
        AudioFormat {
            codec: AudioCodec::PcmS16Be,
            sample_rate: 48_000,
            channels: 1,
            frames_per_packet: 480,
        }
    }

    /// Two outputs at once (AAC and big-endian PCM), volume ramps, flush. SDL 2's dummy
    /// driver (the bundled SDL of the release build) opens one device at a time, unlike
    /// SDL 3 and SDL 2's PipeWire, PulseAudio and ALSA drivers; there the two are checked
    /// one after the other.
    fn audio_outputs_mix_and_ramp() {
        let mut main = AudioOutput::open(aac_format()).unwrap();
        // Both handles can move to other threads (tokio tasks in the receiver).
        assert_send(&main);
        match AudioOutput::open(pcm_format()) {
            Ok(mut alt) => {
                assert_send(&alt);
                fill_main(&mut main);
                let alt_queued = fill_alt(&mut alt);
                ramp_and_drain(&mut main, &mut alt, alt_queued);
            }
            Err(err) if err.to_string().contains("already open") => {
                println!("  one device at a time on this SDL ({err}); one after the other");
                fill_main(&mut main);
                main.flush();
                assert_eq!(main.queued_duration(), Duration::ZERO);
                drop(main);
                let mut alt = AudioOutput::open(pcm_format()).unwrap();
                let alt_queued = fill_alt(&mut alt);
                thread::sleep(Duration::from_millis(150));
                assert!(alt.queued_duration() < alt_queued);
                alt.flush();
                assert_eq!(alt.queued_duration(), Duration::ZERO);
            }
            Err(err) => panic!("opening a second output: {err}"),
        }
    }

    /// Queues the AAC clip (0.5 s) and checks the volume ramp.
    fn fill_main(main: &mut AudioOutput) {
        for (frame, timestamp) in adts_frames(AAC_CLIP).iter().zip((0u32..).step_by(1024)) {
            main.push(frame.payload, timestamp).unwrap();
        }
        let main_queued = main.queued_duration();
        // 0.5 s were queued; the dummy device plays in real time.
        assert!(main_queued > Duration::from_millis(250), "{main_queued:?}");
        main.ramp_volume(db_to_gain(-12.0), Duration::from_millis(200));
        assert!((main.volume() - db_to_gain(-12.0)).abs() < 1e-6);
        main.set_volume(1.0);
    }

    /// Queues 0.5 s of a tone; returns how much is queued.
    fn fill_alt(alt: &mut AudioOutput) -> Duration {
        let tone: Vec<u8> = (0..24_000u32)
            .flat_map(|i| if i % 48 < 24 { 8_000i16 } else { -8_000 }.to_be_bytes())
            .collect();
        alt.push(&tone, 0).unwrap();
        let alt_queued = alt.queued_duration();
        assert!(alt_queued > Duration::from_millis(250), "{alt_queued:?}");
        alt_queued
    }

    /// Both playing: queued time goes down while the devices play, and flush empties both.
    fn ramp_and_drain(main: &mut AudioOutput, alt: &mut AudioOutput, alt_queued: Duration) {
        thread::sleep(Duration::from_millis(150));
        assert!(alt.queued_duration() < alt_queued);
        main.flush();
        alt.flush();
        assert_eq!(main.queued_duration(), Duration::ZERO);
        assert_eq!(alt.queued_duration(), Duration::ZERO);
    }

    /// A stream starts behind its cushion, fills lost packets with exactly their length,
    /// refills the cushion when a packet comes after the queue ran dry (but not after a
    /// pause), drops old packets, and drops packets when far too much is queued.
    fn audio_cushion_and_drift_cap() {
        let mut out = AudioOutput::open(pcm_format()).unwrap();
        // A fixed cushion (the adaptive range collapsed to one value) keeps the timing here
        // predictable; the adaptation itself is tested in `playout`.
        out.set_playout(PlayoutRange::new(
            Duration::from_millis(100),
            Duration::from_millis(100),
        ));
        // 10 ms of mono 16-bit audio: 480 RTP ticks.
        let chunk = vec![0x10u8; 960];
        // The timestamp of the next chunk after `lost` chunks that never arrive.
        let mut sent = 0u32;
        let mut next = |lost: u32| {
            sent += 480 * lost;
            sent += 480;
            sent - 480
        };
        out.push(&chunk, next(0)).unwrap();
        let queued = out.queued_duration();
        // Cushion plus the chunk, less at most one device buffer already taken.
        assert!(queued >= Duration::from_millis(95), "{queued:?}");

        // Two chunks lost: their 20 ms are filled with silence.
        out.push(&chunk, next(2)).unwrap();
        assert_eq!(out.concealed(), Duration::from_millis(20));
        // A duplicate is dropped undecoded.
        out.push(&chunk, 0).unwrap();
        assert_eq!(out.late_packets(), 1);

        thread::sleep(Duration::from_millis(250));
        assert_eq!(out.queued_duration(), Duration::ZERO);
        out.push(&chunk, next(0)).unwrap();
        assert_eq!(out.underruns(), 1, "ran dry 250 ms after the last packet");

        thread::sleep(Duration::from_millis(700));
        out.push(&chunk, next(0)).unwrap();
        assert_eq!(out.underruns(), 1, "a pause of 700 ms is not an underrun");

        for _ in 0..60 {
            out.push(&chunk, next(0)).unwrap();
        }
        assert!(out.dropped_packets() > 0);
        // The hard cap: the range's maximum plus a third.
        let queued = out.queued_duration();
        assert!(queued <= Duration::from_millis(100 + 34 + 10), "{queued:?}");
    }

    /// SDL 2 stops a playback device it has lost (unplugged, or the sound server went away)
    /// and from then on plays nothing it is given; the device has to be closed and another
    /// opened. Here SDL's disk driver writes into a pipe whose reader goes away after the
    /// first 4 KiB, so its next write fails, which SDL takes for a lost device. The output
    /// says so, with `AudioClosed` as when SDL shuts down (the receiver opens the stream's
    /// output again then), instead of taking audio no one hears for as long as the stream
    /// lasts.
    fn audio_output_reports_a_lost_device() {
        println!("test audio_output_reports_a_lost_device ...");
        let fifo = disk_output();
        let (mut out, timestamp) = lose_an_output(&fifo);
        let chunk = vec![0x10u8; 960];
        // Closed for good, not reopened behind the caller's back.
        assert!(matches!(
            out.push(&chunk, timestamp + 480),
            Err(MediaError::AudioClosed)
        ));
        drop(out);
        // An output opened afterwards gets a device of its own.
        let listener = listen(fifo, None);
        let mut again = AudioOutput::open(pcm_format()).unwrap();
        again.push(&chunk, 0).unwrap();
        drop(again);
        listener.join().unwrap();
        println!("test audio_output_reports_a_lost_device ... ok");
    }

    /// The pipe SDL's disk driver writes playback into.
    fn disk_output() -> PathBuf {
        PathBuf::from(std::env::var_os("SDL_DISKAUDIOFILE").unwrap())
    }

    /// Opens `fifo` for reading on a thread and reads `bytes` bytes from it, or all until SDL
    /// closes it; returns how many it read. Opening a pipe waits for its writer: SDL opening
    /// the device.
    fn listen(fifo: PathBuf, bytes: Option<usize>) -> thread::JoinHandle<u64> {
        thread::spawn(move || {
            let mut pipe = std::fs::File::open(fifo).unwrap();
            match bytes {
                Some(n) => {
                    pipe.read_exact(&mut vec![0; n]).unwrap();
                    u64::try_from(n).unwrap()
                }
                None => std::io::copy(&mut pipe, &mut std::io::sink()).unwrap(),
            }
        })
    }

    /// Plays into the disk driver's pipe, whose reader goes away after the first 4 KiB, until
    /// the output reports its device lost; returns the output and the next RTP timestamp.
    fn lose_an_output(fifo: &Path) -> (AudioOutput, u32) {
        let listener = listen(fifo.to_owned(), Some(4096));
        let mut out = AudioOutput::open(pcm_format()).unwrap();
        // 10 ms of mono 16-bit audio: 480 RTP ticks.
        let chunk = vec![0x10u8; 960];
        let deadline = Instant::now() + Duration::from_secs(3);
        let mut timestamp = 0u32;
        let err = loop {
            if let Err(err) = out.push(&chunk, timestamp) {
                break err;
            }
            assert!(
                Instant::now() < deadline,
                "the lost device still took audio after 3 s"
            );
            timestamp += 480;
            thread::sleep(Duration::from_millis(10));
        };
        assert!(matches!(err, MediaError::AudioClosed), "{err}");
        assert_eq!(out.queued_duration(), Duration::ZERO);
        listener.join().unwrap();
        (out, timestamp)
    }

    /// SDL's audio goes away and comes back, as when the sound server restarts: a device is
    /// lost, then for a while no device opens (the disk driver's pipe is a directory, and the
    /// microphone's input file is missing). An output and a microphone opened meanwhile wait
    /// instead of failing, while SDL's audio is restarted again and again, and play and
    /// capture once devices open again.
    fn audio_comes_back_after_an_outage() {
        println!("test audio_comes_back_after_an_outage ...");
        outage_and_back();
        println!("test audio_comes_back_after_an_outage ... ok");
    }

    /// The same while `run_ui` holds SDL's audio for the window: SDL's audio does not start
    /// again by itself then, the case where a sound server restart left the receiver silent.
    fn audio_comes_back_while_the_window_is_open() {
        println!("test audio_comes_back_while_the_window_is_open ...");
        let (tx, rx) = mpsc::channel();
        let (event_tx, _event_rx) = tokio::sync::mpsc::unbounded_channel();
        let scenario = thread::spawn(move || {
            // The window is up once the screen is known: SDL's audio is held from then on.
            let deadline = Instant::now() + Duration::from_secs(5);
            while carplay_media::screen_info().is_none() {
                assert!(Instant::now() < deadline, "no window within 5 s");
                thread::sleep(Duration::from_millis(10));
            }
            outage_and_back();
            tx.send(UiCommand::Quit).unwrap();
        });
        let cfg = UiConfig {
            width: 256,
            height: 144,
            fullscreen: false,
            borderless: false,
            title: "carplay-media test".to_owned(),
        };
        run_ui(cfg, rx, event_tx).unwrap();
        scenario.join().unwrap();
        println!("test audio_comes_back_while_the_window_is_open ... ok");
    }

    fn outage_and_back() {
        let fifo = disk_output();
        let input = PathBuf::from(std::env::var_os("SDL_DISKAUDIOFILEIN").unwrap());
        let (lost, _) = lose_an_output(&fifo);
        drop(lost);
        // The sound server is away: SDL can open neither device.
        std::fs::remove_file(&fifo).unwrap();
        std::fs::create_dir(&fifo).unwrap();
        let mut out = AudioOutput::open(pcm_format()).expect("an output waits for SDL's audio");
        let (mic, mut chunks) =
            AudioInput::open(16_000, 1, 320).expect("a microphone waits for SDL's audio");
        let chunk = vec![0x10u8; 960];
        let mut timestamp = 0u32;
        let mut push_for = |out: &mut AudioOutput, time: Duration| {
            let end = Instant::now() + time;
            while Instant::now() < end {
                out.push(&chunk, timestamp)
                    .expect("packets dropped while waiting");
                timestamp += 480;
                thread::sleep(Duration::from_millis(10));
            }
        };
        push_for(&mut out, Duration::from_secs(1));
        assert_eq!(out.queued_duration(), Duration::ZERO);
        assert!(matches!(
            chunks.try_recv(),
            Err(tokio::sync::mpsc::error::TryRecvError::Empty)
        ));
        // Back.
        std::fs::write(&input, vec![0x20u8; 3200]).unwrap();
        std::fs::remove_dir(&fifo).unwrap();
        let made = Command::new("mkfifo").arg(&fifo).status();
        assert!(matches!(made, Ok(s) if s.success()), "mkfifo: {made:?}");
        let listener = listen(fifo.clone(), None);
        // SDL's audio is restarted at most every 4 s.
        let deadline = Instant::now() + Duration::from_secs(10);
        while out.queued_duration().is_zero() {
            assert!(
                Instant::now() < deadline,
                "the output got no device within 10 s"
            );
            push_for(&mut out, Duration::from_millis(50));
        }
        while chunks.try_recv().is_err() {
            assert!(
                Instant::now() < deadline,
                "the microphone got no device within 10 s"
            );
            thread::sleep(Duration::from_millis(10));
        }
        drop(mic);
        wait_for_close(&mut chunks);
        drop(out);
        assert!(listener.join().unwrap() > 0);
        std::fs::remove_file(&input).unwrap();
    }

    /// SDL 2 also stops an output's device while the output has nothing to play (between two
    /// of a stream's sounds), which the output learns only when it is next given audio. That
    /// is a lost device all the same: an output opened while no device opens waits for SDL's
    /// audio instead of failing, and plays once the pipe is back; the idle output's device is
    /// closed by the restart, and it reports `AudioClosed` when it is next given audio.
    fn an_idle_lost_output_counts_as_lost() {
        println!("test an_idle_lost_output_counts_as_lost ...");
        let fifo = disk_output();
        // Given nothing, SDL's device writes silence into the pipe; the pipe's reader takes
        // 4 KiB and goes, and SDL's next write fails.
        let listener = listen(fifo.clone(), Some(4096));
        let mut idle = AudioOutput::open(pcm_format()).unwrap();
        let chunk = vec![0x10u8; 960];
        listener.join().unwrap();
        thread::sleep(Duration::from_millis(300));
        // The sound server is away.
        std::fs::remove_file(&fifo).unwrap();
        std::fs::create_dir(&fifo).unwrap();
        let mut out = AudioOutput::open(pcm_format()).expect("an output waits for SDL's audio");
        // Back.
        std::fs::remove_dir(&fifo).unwrap();
        let made = Command::new("mkfifo").arg(&fifo).status();
        assert!(matches!(made, Ok(s) if s.success()), "mkfifo: {made:?}");
        let listener = listen(fifo.clone(), None);
        let deadline = Instant::now() + Duration::from_secs(10);
        let mut timestamp = 0u32;
        while out.queued_duration().is_zero() {
            assert!(
                Instant::now() < deadline,
                "the output got no device within 10 s"
            );
            out.push(&chunk, timestamp).unwrap();
            timestamp += 480;
            thread::sleep(Duration::from_millis(10));
        }
        assert!(matches!(idle.push(&chunk, 0), Err(MediaError::AudioClosed)));
        drop(idle);
        drop(out);
        assert!(listener.join().unwrap() > 0);
        println!("test an_idle_lost_output_counts_as_lost ... ok");
    }

    /// SDL 2 goes on calling back a capture device it has lost, with silence: the microphone
    /// closes its chunk channel instead, so the receiver opens it again (here ALSA's capture
    /// fails once the `file` plugin cannot write to `/dev/full`).
    fn microphone_reports_a_lost_device() {
        println!("test microphone_reports_a_lost_device ...");
        let (input, mut chunks) = match AudioInput::open(16_000, 1, 320) {
            Ok(opened) => opened,
            Err(err) => {
                println!("  no ALSA capture with this SDL ({err}); skipped");
                return;
            }
        };
        let deadline = Instant::now() + Duration::from_secs(3);
        loop {
            match chunks.try_recv() {
                Err(tokio::sync::mpsc::error::TryRecvError::Disconnected) => break,
                _ if Instant::now() > deadline => panic!("capture channel still open after 3 s"),
                Ok(_) => {}
                Err(tokio::sync::mpsc::error::TryRecvError::Empty) => {
                    thread::sleep(Duration::from_millis(5));
                }
            }
        }
        drop(input);
        println!("test microphone_reports_a_lost_device ... ok");
    }

    /// 20 ms mono chunks at 16 kHz from the dummy capture device.
    fn microphone_chunks() {
        let (input, mut chunks) = AudioInput::open(16_000, 1, 320).unwrap();
        let deadline = Instant::now() + Duration::from_secs(3);
        let mut received = 0;
        while received < 5 && Instant::now() < deadline {
            match chunks.try_recv() {
                Ok(chunk) => {
                    assert_eq!(chunk.samples.len(), 320);
                    assert_eq!(chunk.dropped_before, 0);
                    received += 1;
                }
                Err(_) => thread::sleep(Duration::from_millis(10)),
            }
        }
        assert_eq!(received, 5, "capture chunks within 3 s");
        drop(input);
        // After the handle is gone the channel closes.
        wait_for_close(&mut chunks);
    }

    /// Waits up to a second for a capture channel to close, taking the chunks still in it.
    fn wait_for_close(chunks: &mut tokio::sync::mpsc::Receiver<CaptureChunk>) {
        let deadline = Instant::now() + Duration::from_secs(1);
        loop {
            match chunks.try_recv() {
                Err(tokio::sync::mpsc::error::TryRecvError::Disconnected) => break,
                _ if Instant::now() > deadline => panic!("capture channel still open"),
                _ => thread::sleep(Duration::from_millis(5)),
            }
        }
    }

    /// A microphone open when the UI shuts SDL down (as after a window failure, when the
    /// receiver runs on without a window) stops, and its channel closes, so the receiver can
    /// tell; a microphone opened afterwards captures again.
    fn microphone_ends_with_sdl() {
        let (early_input, mut early_chunks) = AudioInput::open(16_000, 1, 320).unwrap();
        let (tx, rx) = mpsc::channel();
        let (event_tx, _event_rx) = tokio::sync::mpsc::unbounded_channel();
        let feeder = thread::spawn(move || {
            thread::sleep(Duration::from_millis(300));
            tx.send(UiCommand::Quit).unwrap();
        });
        let cfg = UiConfig {
            width: 256,
            height: 144,
            fullscreen: false,
            borderless: false,
            title: "carplay-media test".to_owned(),
        };
        run_ui(cfg, rx, event_tx).unwrap();
        feeder.join().unwrap();
        // The handle is still held, but SDL is gone.
        wait_for_close(&mut early_chunks);
        drop(early_input);

        let (input, mut chunks) = AudioInput::open(16_000, 1, 320).unwrap();
        let deadline = Instant::now() + Duration::from_secs(3);
        while chunks.try_recv().is_err() {
            assert!(Instant::now() < deadline, "no capture chunk within 3 s");
            thread::sleep(Duration::from_millis(10));
        }
        drop(input);
        wait_for_close(&mut chunks);
    }

    fn ui_renders_home_and_video() {
        let dir = PathBuf::from(std::env::var_os(CHILD_ENV).unwrap());
        // An audio output opened before the UI must stop cleanly when the UI shuts SDL down.
        let mut early_output = AudioOutput::open(aac_format()).unwrap();

        let avc = h264::annexb_to_avcc(H264_CLIP).unwrap();
        let hvc = hevc::annexb_to_hvcc(HEVC_CLIP).unwrap();
        let (tx, rx) = mpsc::channel();
        let (event_tx, mut event_rx) = tokio::sync::mpsc::unbounded_channel();
        let feeder = thread::spawn(move || {
            let pause = |ms| thread::sleep(Duration::from_millis(ms));
            let send = |c| tx.send(c).unwrap();
            pause(300);
            send(UiCommand::Home(Box::new(carplay_ui::HomeModel {
                connection: carplay_ui::Connection::PairingCode {
                    code: "123456".to_owned(),
                },
                ..carplay_ui::HomeModel::default()
            })));
            pause(300);
            send(UiCommand::VideoConfig {
                codec: VideoCodec::H264,
                config: Bytes::from(avc.config.clone()),
            });
            for au in &avc.access_units {
                send(UiCommand::VideoFrame {
                    data: Bytes::from(au.clone()),
                });
                pause(33);
            }
            pause(200);
            // Session ends but the last picture stays up.
            send(UiCommand::EndVideo {
                keep_last_frame: true,
            });
            send(UiCommand::Home(Box::new(carplay_ui::HomeModel {
                connection: carplay_ui::Connection::Idle,
                ..carplay_ui::HomeModel::default()
            })));
            pause(300);
            send(UiCommand::ClearVideo);
            pause(300);
            // A new session with HEVC; burst the frames so late ones get dropped.
            send(UiCommand::VideoConfig {
                codec: VideoCodec::Hevc,
                config: Bytes::from(hvc.config.clone()),
            });
            for au in &hvc.access_units {
                send(UiCommand::VideoFrame {
                    data: Bytes::from(au.clone()),
                });
            }
            pause(300);
            send(UiCommand::Quit);
        });

        let cfg = UiConfig {
            width: 256,
            height: 144,
            fullscreen: false,
            borderless: false,
            title: "carplay-media test".to_owned(),
        };
        let started = Instant::now();
        run_ui(cfg, rx, event_tx).unwrap();
        feeder.join().unwrap();
        assert!(started.elapsed() < Duration::from_secs(20));
        // Nothing generated input, and Quit came from the command, not the window.
        assert!(event_rx.try_recv().is_err());

        // SDL is gone: the early output reports it instead of touching a stale device.
        let frames = adts_frames(AAC_CLIP);
        assert!(matches!(
            early_output.push(frames[0].payload, 0),
            Err(MediaError::AudioClosed)
        ));
        assert_eq!(early_output.queued_duration(), Duration::ZERO);

        check_frames(&dir);
    }

    /// A touch held on CarPlay when the video goes away (the receiver's home screen opens, or
    /// the session ends) is lifted then, so the next touch on CarPlay counts from its press.
    fn ui_lifts_held_touches_when_video_goes() {
        // The feeder pushes mouse presses into SDL's event queue, as if the window had them.
        // Its sender needs SDL's event subsystem, set up here on the main thread; run_ui
        // shares it and leaves it to this test to shut down.
        let sdl = sdl2::init().unwrap();
        let sdl_events = sdl.event().unwrap();
        let mouse = sdl_events.event_sender();
        let avc = h264::annexb_to_avcc(H264_CLIP).unwrap();
        let (tx, rx) = mpsc::channel();
        let (event_tx, mut event_rx) = tokio::sync::mpsc::unbounded_channel();
        let feeder = thread::spawn(move || {
            let pause = |ms| thread::sleep(Duration::from_millis(ms));
            let send = |c| tx.send(c).unwrap();
            let video = || {
                for au in &avc.access_units {
                    send(UiCommand::VideoFrame {
                        data: Bytes::from(au.clone()),
                    });
                }
            };
            let button = |down: bool, x: i32, y: i32| {
                let (timestamp, window_id, which, mouse_btn, clicks) =
                    (0, 0, 0, MouseButton::Left, 1);
                let event = if down {
                    Event::MouseButtonDown {
                        timestamp,
                        window_id,
                        which,
                        mouse_btn,
                        clicks,
                        x,
                        y,
                    }
                } else {
                    Event::MouseButtonUp {
                        timestamp,
                        window_id,
                        which,
                        mouse_btn,
                        clicks,
                        x,
                        y,
                    }
                };
                mouse.push_event(event).unwrap();
            };
            pause(300);
            send(UiCommand::VideoConfig {
                codec: VideoCodec::H264,
                config: Bytes::from(avc.config.clone()),
            });
            video();
            pause(300);
            button(true, 128, 72);
            pause(200);
            // The home screen opens with the button still down; it is let go there.
            send(UiCommand::ClearVideo);
            pause(200);
            button(false, 128, 72);
            pause(200);
            // Back on CarPlay, a click.
            video();
            pause(300);
            button(true, 10, 10);
            pause(100);
            button(false, 10, 10);
            pause(200);
            send(UiCommand::Quit);
        });

        let cfg = UiConfig {
            width: 256,
            height: 144,
            fullscreen: false,
            borderless: false,
            title: "carplay-media test".to_owned(),
        };
        run_ui(cfg, rx, event_tx).unwrap();
        feeder.join().unwrap();
        drop(sdl_events);
        drop(sdl);

        let mut events = Vec::new();
        while let Ok(event) = event_rx.try_recv() {
            events.push(event);
        }
        let touch = |x, y, down| {
            UiEvent::Touch(TouchEvent {
                finger: 0,
                x,
                y,
                down,
            })
        };
        assert_eq!(
            events,
            [
                touch(128, 72, true),
                touch(128, 72, false),
                touch(10, 10, true),
                touch(10, 10, false),
            ]
        );
    }

    /// A key pressed on the home screen and let go once CarPlay has taken the window (Enter
    /// on a home screen button that brings CarPlay back, still held when it is back) is let
    /// go on the home screen too: its next press there presses again, instead of counting as
    /// a repeat of the old press, which the home screen ignores.
    fn ui_home_lets_go_of_keys_released_on_carplay() {
        // Keys are pushed into SDL's event queue as in `ui_lifts_held_touches_when_video_goes`.
        let sdl = sdl2::init().unwrap();
        let sdl_events = sdl.event().unwrap();
        let keyboard = sdl_events.event_sender();
        let avc = h264::annexb_to_avcc(H264_CLIP).unwrap();
        let (tx, rx) = mpsc::channel();
        let (event_tx, mut event_rx) = tokio::sync::mpsc::unbounded_channel();
        let feeder = thread::spawn(move || {
            let pause = |ms| thread::sleep(Duration::from_millis(ms));
            let send = |c| tx.send(c).unwrap();
            let key = |down: bool, keycode: Keycode, scancode: Scancode| {
                let (timestamp, window_id, keymod, repeat) = (0, 0, Mod::NOMOD, false);
                let (keycode, scancode) = (Some(keycode), Some(scancode));
                let event = if down {
                    Event::KeyDown {
                        timestamp,
                        window_id,
                        keycode,
                        scancode,
                        keymod,
                        repeat,
                    }
                } else {
                    Event::KeyUp {
                        timestamp,
                        window_id,
                        keycode,
                        scancode,
                        keymod,
                        repeat,
                    }
                };
                keyboard.push_event(event).unwrap();
            };
            send(UiCommand::Home(Box::new(carplay_ui::HomeModel {
                connection: carplay_ui::Connection::Idle,
                ..carplay_ui::HomeModel::default()
            })));
            pause(300);
            // Down focuses "Pair a new iPhone"; Enter presses it.
            key(true, Keycode::DOWN, Scancode::Down);
            key(false, Keycode::DOWN, Scancode::Down);
            pause(200);
            key(true, Keycode::RETURN, Scancode::Return);
            pause(200);
            // CarPlay takes the window while Enter is down, and Enter is let go there.
            send(UiCommand::VideoConfig {
                codec: VideoCodec::H264,
                config: Bytes::from(avc.config.clone()),
            });
            for au in &avc.access_units {
                send(UiCommand::VideoFrame {
                    data: Bytes::from(au.clone()),
                });
            }
            pause(300);
            key(false, Keycode::RETURN, Scancode::Return);
            pause(100);
            // Back on the home screen, the focus is on its main control again.
            send(UiCommand::ClearVideo);
            pause(300);
            key(true, Keycode::RETURN, Scancode::Return);
            key(false, Keycode::RETURN, Scancode::Return);
            pause(300);
            send(UiCommand::Quit);
        });

        // The size the home screen tests in carplay-ui use, so the same page layout.
        let cfg = UiConfig {
            width: 800,
            height: 480,
            fullscreen: false,
            borderless: false,
            title: "carplay-media test".to_owned(),
        };
        run_ui(cfg, rx, event_tx).unwrap();
        feeder.join().unwrap();
        drop(sdl_events);
        drop(sdl);

        let mut events = Vec::new();
        while let Ok(event) = event_rx.try_recv() {
            events.push(event);
        }
        let pair = UiEvent::Home(carplay_ui::HomeAction::OpenPairing);
        assert_eq!(events, [pair.clone(), pair]);
    }

    /// Closing the window ends `run_ui` at once, while the app still holds its command sender
    /// and sends nothing (it is busy stopping): the video worker, asleep until a command
    /// comes, is not waited for. It ends once the app hangs up.
    fn ui_closes_while_the_app_is_still_busy() {
        // The closer pushes the window's Quit into SDL's event queue; its sender needs SDL's
        // event subsystem, set up here on the main thread and shut down by this test.
        let sdl = sdl2::init().unwrap();
        let sdl_events = sdl.event().unwrap();
        let window = sdl_events.event_sender();
        let (tx, rx) = mpsc::channel();
        let (event_tx, mut event_rx) = tokio::sync::mpsc::unbounded_channel();
        let (returned_tx, returned_rx) = mpsc::channel();
        let closer = thread::spawn(move || {
            thread::sleep(Duration::from_millis(500));
            let closed = Instant::now();
            window.push_event(Event::Quit { timestamp: 0 }).unwrap();
            // The app hangs up only after the window is gone (or, if `run_ui` waits for it
            // anyway, after a while, so the test fails instead of hanging).
            let returned = returned_rx.recv_timeout(Duration::from_secs(5)).ok();
            drop(tx);
            returned.map(|at: Instant| at.duration_since(closed))
        });

        let cfg = UiConfig {
            width: 256,
            height: 144,
            fullscreen: false,
            borderless: false,
            title: "carplay-media test".to_owned(),
        };
        run_ui(cfg, rx, event_tx).unwrap();
        returned_tx.send(Instant::now()).unwrap();
        let took = closer.join().unwrap();
        drop(sdl_events);
        drop(sdl);

        assert!(
            took.is_some_and(|took| took < Duration::from_secs(1)),
            "run_ui returned {took:?} after the window closed"
        );
        assert_eq!(event_rx.try_recv().ok(), Some(UiEvent::Quit));
    }

    fn saved_frames(dir: &Path) -> Vec<Bmp> {
        let mut paths: Vec<PathBuf> = std::fs::read_dir(dir)
            .unwrap()
            .filter_map(Result::ok)
            .map(|e| e.path())
            .filter(|p| p.extension().is_some_and(|e| e == "bmp"))
            .collect();
        paths.sort();
        paths
            .iter()
            .filter_map(|p| parse_bmp(&std::fs::read(p).ok()?))
            .collect()
    }

    /// What the presented frames must contain: the home screen (light text on its dark
    /// background), the H.264 picture, and the HEVC picture.
    fn check_frames(dir: &Path) {
        let frames = saved_frames(dir);
        assert!(frames.len() >= 3, "{} frames saved", frames.len());
        for frame in &frames {
            assert_eq!((frame.width, frame.height), (256, 144));
        }
        // The dark palette's backdrop (a night sky over a road), and text drawn on it.
        let is_backdrop = |p: (u8, u8, u8)| p.0.max(p.1).max(p.2) < 0x60;
        let is_ink = |p: (u8, u8, u8)| p.0.min(p.1).min(p.2) > 200;
        let is_text_screen = |f: &Bmp| {
            let bg = f.pixels.iter().filter(|&&p| is_backdrop(p)).count();
            let ink = f.pixels.iter().filter(|&&p| is_ink(p)).count();
            bg > f.pixels.len() / 2 && ink > 50
        };
        let is_video = |f: &Bmp| {
            // testsrc2 is colourful across the frame.
            let colourful = f
                .pixels
                .iter()
                .filter(|&&(r, g, b)| r.max(g).max(b) - r.min(g).min(b) > 60)
                .count();
            colourful > f.pixels.len() / 4
        };
        let text_frames = frames.iter().filter(|f| is_text_screen(f)).count();
        let video_frames = frames.iter().filter(|f| is_video(f)).count();
        assert!(text_frames >= 2, "{text_frames} home screen frames");
        assert!(video_frames >= 2, "{video_frames} video frames");
        // The text starts at the left margin: the first column with ink is in the left
        // quarter.
        let status = frames.iter().find(|f| is_text_screen(f)).unwrap();
        let first_ink = (0..status.width)
            .find(|&x| (0..status.height).any(|y| is_ink(status.at(x, y))))
            .unwrap();
        assert!(
            first_ink < status.width / 4,
            "text starts at x = {first_ink}"
        );
    }
}
