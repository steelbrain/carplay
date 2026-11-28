//! The UI thread: window, video and home-screen rendering, and input.
//!
//! Two threads cooperate:
//!
//! - `run_ui` (the caller's main thread) owns SDL video, the window, the renderer and the
//!   event queue. It sleeps in `SDL_WaitEventTimeout`, so it wakes for input, for a user
//!   event the worker pushes, and when the home screen wants its next frame.
//! - A worker thread (`carplay-video`) owns the command receiver and the decoder. It sleeps
//!   until a command comes. It decodes every access unit (H.264/HEVC need all of them as
//!   references) but publishes only the newest picture: if the UI has not shown the previous
//!   one yet, it is replaced, so late frames are dropped instead of queued.
//!
//! While CarPlay video is on screen, input goes to the phone. Otherwise the window shows the
//! home screen ([`carplay_ui::HomeUi`], painted by [`super::home`]) and input goes there; its
//! actions come back as [`UiEvent::Home`].

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, TryRecvError};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Instant;

use carplay_ui::HomeModel;

use sdl2::event::{Event, EventSender, WindowEvent};
use sdl2::keyboard::Keycode;
use sdl2::mouse::MouseButton;
use sdl2::pixels::{Color, PixelFormatEnum};
use sdl2::rect::Rect;
use sdl2::render::{ScaleMode, Texture, TextureCreator, WindowCanvas};
use sdl2::video::WindowContext;
use sdl2::{AudioSubsystem, EventPump, EventSubsystem, Sdl, VideoSubsystem};
use tokio::sync::mpsc::UnboundedSender;

use crate::frame::{ColorSpace, PixelFormat};
use crate::input::{Pointer, TouchTracker};
use crate::layout::{Letterbox, PixelRect};
use crate::linux::decoder::VideoDecoder;
use crate::linux::ffi;
use crate::linux::ffi::avshim::VideoFrame;
use crate::linux::home::{Geometry, Home};
use crate::{Key, MediaError, NavKey, UiCommand, UiConfig, UiEvent};

/// Mouse events SDL synthesizes from touches carry this mouse id.
const SDL_TOUCH_MOUSEID: u32 = u32::MAX;
/// Longest the UI thread sleeps without checking the shared state. The worker wakes it for
/// every change, so this is only a backstop.
const UI_POLL_MS: u32 = 10_000;

/// Runs the head unit screen until [`UiCommand::Quit`], until every command sender is
/// dropped, or until the user closes the window (after sending [`UiEvent::Quit`]).
///
/// Call it on the main thread: SDL wants video initialized and events pumped there. Before
/// creating the window it sets these SDL hints (environment variables still override them):
/// `SDL_NO_SIGNAL_HANDLERS=1` (the application handles SIGINT/SIGTERM),
/// `SDL_TOUCH_MOUSE_EVENTS=0` and `SDL_MOUSE_TOUCH_EVENTS=0` (touches and the mouse are read
/// separately), and `SDL_VIDEO_MINIMIZE_ON_FOCUS_LOSS=0` (a fullscreen kiosk window stays up).
/// The video driver is SDL's choice (Wayland, X11, KMS/DRM, ...) unless `SDL_VIDEODRIVER`
/// is set.
///
/// When it returns, SDL is shut down: open [`AudioOutput`](crate::AudioOutput)s are closed
/// and report [`MediaError::AudioClosed`] from then on, and open
/// [`AudioInput`](crate::AudioInput)s stop and close their chunk channels.
// Owned arguments: the UI lives as long as these channels, and the caller has no use for them
// afterwards.
#[allow(clippy::needless_pass_by_value)]
pub fn run_ui(
    cfg: UiConfig,
    commands: Receiver<UiCommand>,
    events: UnboundedSender<UiEvent>,
) -> Result<(), MediaError> {
    cfg.validate()?;
    for (name, value) in [
        ("SDL_NO_SIGNAL_HANDLERS", "1"),
        ("SDL_TOUCH_MOUSE_EVENTS", "0"),
        ("SDL_MOUSE_TOUCH_EVENTS", "0"),
        ("SDL_VIDEO_MINIMIZE_ON_FOCUS_LOSS", "0"),
    ] {
        sdl2::hint::set(name, value);
    }
    let mut core = SdlCore::init()?;
    let result = run_window(&mut core, &cfg, commands, &events);
    core.shutdown();
    result
}

/// SDL objects whose creation and destruction change SDL's subsystem reference counts; they
/// are only created and dropped under the audio gate (see `ffi::sdl`).
struct SdlCore {
    pump: EventPump,
    _audio: Option<AudioSubsystem>,
    event: EventSubsystem,
    video: VideoSubsystem,
    sdl: Sdl,
}

impl SdlCore {
    fn init() -> Result<Self, MediaError> {
        let sdl = ffi::sdl::exclusive(sdl2::init).map_err(MediaError::Sdl)?;
        // From here on dropping `sdl` may run SDL_Quit, which must go through `shutdown`.
        let parts = ffi::sdl::exclusive(|| -> Result<_, String> {
            let video = sdl.video()?;
            let event = sdl.event()?;
            // Initializing audio here keeps its setup on the main thread; outputs opened
            // later from other threads only add references.
            let audio = sdl
                .audio()
                .inspect_err(|err| tracing::warn!("SDL audio unavailable: {err}"))
                .ok();
            let pump = sdl.event_pump()?;
            Ok((video, event, audio, pump))
        });
        match parts {
            Ok((video, event, audio, pump)) => Ok(Self {
                pump,
                _audio: audio,
                event,
                video,
                sdl,
            }),
            Err(err) => {
                ffi::sdl::shutdown(move || drop(sdl));
                Err(MediaError::Sdl(err))
            }
        }
    }

    fn shutdown(self) {
        ffi::sdl::shutdown(move || drop(self));
    }
}

/// State handed from the worker to the UI thread.
#[derive(Debug, Default)]
struct Shared {
    state: Mutex<SharedState>,
    /// Set by the UI when it returns. The worker then stops at its next command (or when the
    /// app hangs up), and pushes no more wake events: it checks this under its lock while
    /// pushing, so SDL can shut down as soon as it is set.
    stopped: Mutex<bool>,
    /// A wake event is queued and not yet handled; avoids flooding SDL's queue.
    wake_pending: AtomicBool,
}

#[derive(Debug, Default)]
struct SharedState {
    /// Newest decoded picture not yet shown, as the decoder left it.
    picture: Option<VideoFrame>,
    /// A new home screen model.
    home: Option<Box<HomeModel>>,
    /// A new CarPlay screen size.
    screen: Option<(u32, u32)>,
    /// Hide video (applied before `picture`).
    hide_video: bool,
    /// The worker has exited; the UI should return.
    quit: bool,
    /// Pictures replaced before the UI showed them.
    dropped: u64,
}

impl Shared {
    fn lock(&self) -> MutexGuard<'_, SharedState> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn stopped(&self) -> MutexGuard<'_, bool> {
        self.stopped.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// Pushes the wake event, at most one at a time.
struct Waker {
    sender: EventSender,
    event_type: u32,
}

impl Waker {
    fn wake(&self, shared: &Shared) {
        if shared.wake_pending.swap(true, Ordering::AcqRel) {
            return;
        }
        // Held while pushing, so SDL cannot shut down meanwhile.
        let stopped = shared.stopped();
        if *stopped {
            return;
        }
        let event = Event::User {
            timestamp: 0,
            window_id: 0,
            type_: self.event_type,
            code: 0,
            data1: std::ptr::null_mut(),
            data2: std::ptr::null_mut(),
        };
        if self.sender.push_event(event).is_err() {
            // SDL's queue is full, so the UI is about to wake and read the state anyway; the
            // next change pushes again.
            shared.wake_pending.store(false, Ordering::Release);
        }
    }
}

fn run_window(
    core: &mut SdlCore,
    cfg: &UiConfig,
    commands: Receiver<UiCommand>,
    events: &UnboundedSender<UiEvent>,
) -> Result<(), MediaError> {
    // Without a desktop session SDL draws straight to the screen: fill it.
    let console = core
        .video
        .current_video_driver()
        .eq_ignore_ascii_case("kmsdrm");
    let fullscreen = cfg.fullscreen || console;
    // A desktop window starts larger on a large screen; other drivers (the console,
    // `dummy` and `offscreen` in tests) keep the CarPlay size.
    let desktop = ["x11", "wayland"]
        .iter()
        .any(|d| core.video.current_video_driver().eq_ignore_ascii_case(d));
    let usable = core.video.display_usable_bounds(0).ok().and_then(|r| {
        (desktop && r.width() > 0 && r.height() > 0).then_some((r.width(), r.height()))
    });
    let (width, height) = if fullscreen {
        (cfg.width, cfg.height)
    } else {
        cfg.starting_window_size(usable)
    };
    let mut builder = core.video.window(&cfg.title, width, height);
    builder.position_centered().resizable().allow_highdpi();
    if fullscreen {
        builder.fullscreen_desktop();
    }
    // Also with fullscreen: the window then stays without a frame if the desktop takes it
    // out of fullscreen.
    if cfg.borderless {
        builder.borderless();
    }
    let window = builder
        .build()
        .map_err(|e| MediaError::Sdl(format!("create window: {e}")))?;
    let mut canvas = window
        .into_canvas()
        .present_vsync()
        .build()
        .map_err(|e| MediaError::Sdl(format!("create renderer: {e}")))?;
    let touchscreen = sdl2::touch::num_touch_devices() > 0;
    // A fullscreen window on a desktop may be driven with a mouse or touchpad: the
    // pointer stays. It is hidden on a touchscreen and without a desktop.
    if console || (fullscreen && touchscreen) {
        core.sdl.mouse().show_cursor(false);
    }
    let screen = crate::types::ScreenInfo {
        touchscreen,
        console,
        resolution: core
            .video
            .current_display_mode(0)
            .ok()
            .and_then(|mode| Some((u32::try_from(mode.w).ok()?, u32::try_from(mode.h).ok()?))),
    };
    tracing::info!(
        touchscreen = screen.touchscreen,
        console = screen.console,
        resolution = ?screen.resolution,
        "screen"
    );
    crate::types::set_screen_info(screen);
    // Text fields on the home screen take typing from a physical keyboard.
    core.video.text_input().start();
    tracing::info!(
        driver = core.video.current_video_driver(),
        renderer = canvas.info().name,
        width,
        height,
        carplay_width = cfg.width,
        carplay_height = cfg.height,
        "UI started"
    );
    let creator = canvas.texture_creator();

    let shared = Arc::new(Shared::default());
    let waker = Waker {
        sender: core.event.event_sender(),
        event_type: ffi::sdl::register_user_event(&core.event)?,
    };
    let worker_shared = Arc::clone(&shared);
    let worker = std::thread::Builder::new()
        .name("carplay-video".to_owned())
        .spawn(move || video_worker(&commands, &worker_shared, &waker))
        .map_err(|e| MediaError::Thread(format!("spawn video worker: {e}")))?;

    let mut ui = Ui {
        cfg: cfg.clone(),
        creator: &creator,
        events,
        touches: TouchTracker::default(),
        nav_held: Vec::new(),
        video: None,
        showing_video: false,
        home: Home::new(&creator, canvas.info().max_texture_width),
    };
    let result = ui.run(&mut core.pump, &mut canvas, &shared);

    let worker_quit = shared.lock().quit;
    *shared.stopped() = true;
    // A worker that has not quit is waiting for the app's next command (the app sends Quit
    // when it stops) and ends then; it no longer touches SDL, so it is not waited for.
    if worker_quit && worker.join().is_err() {
        tracing::error!("video worker panicked");
    }
    let dropped = shared.lock().dropped;
    tracing::info!(dropped_late_frames = dropped, "UI stopped");
    result
}

struct VideoTexture<'a> {
    texture: Texture<'a>,
    width: u32,
    height: u32,
    format: PixelFormat,
    color: (ColorSpace, bool),
}

struct Ui<'a> {
    cfg: UiConfig,
    creator: &'a TextureCreator<WindowContext>,
    events: &'a UnboundedSender<UiEvent>,
    touches: TouchTracker,
    /// Knob keys pressed while CarPlay was on screen and not yet released.
    nav_held: Vec<NavKey>,
    video: Option<VideoTexture<'a>>,
    /// CarPlay video fills the window; otherwise the home screen does.
    showing_video: bool,
    home: Home<'a, WindowContext>,
}

enum Flow {
    Continue,
    Redraw,
    Quit,
}

impl Ui<'_> {
    fn run(
        &mut self,
        pump: &mut EventPump,
        canvas: &mut WindowCanvas,
        shared: &Shared,
    ) -> Result<(), MediaError> {
        let mut dirty = true;
        loop {
            let first = if dirty {
                pump.poll_event()
            } else {
                pump.wait_event_timeout(self.wait_ms())
            };
            let mut batch: Vec<Event> = first.into_iter().collect();
            batch.extend(pump.poll_iter());
            let geometry = Geometry {
                window: canvas.window().size(),
                output: canvas.output_size().map_err(MediaError::Sdl)?,
            };
            for event in batch {
                match self.handle_event(&event, geometry) {
                    Flow::Continue => {}
                    Flow::Redraw => dirty = true,
                    Flow::Quit => return Ok(()),
                }
            }

            shared.wake_pending.store(false, Ordering::Release);
            let (picture, home, screen, hide, quit) = {
                let mut state = shared.lock();
                (
                    state.picture.take(),
                    state.home.take(),
                    state.screen.take(),
                    std::mem::take(&mut state.hide_video),
                    state.quit,
                )
            };
            if quit {
                return Ok(());
            }
            if hide && self.showing_video {
                self.showing_video = false;
                // Touches held on CarPlay end with it: the phone sees them lifted, and a
                // press on the next CarPlay screen starts a touch again.
                for released in self.touches.release_all() {
                    let _ = self.events.send(UiEvent::Touch(released));
                }
                dirty = true;
            }
            if let Some(model) = home
                && self.home.set_model(*model)
            {
                dirty |= !self.showing_video;
            }
            if let Some((width, height)) = screen {
                self.cfg.width = width;
                self.cfg.height = height;
                dirty = true;
            }
            if let Some(picture) = picture {
                match self.upload(&picture) {
                    Ok(()) => {
                        if !self.showing_video {
                            // CarPlay takes the window: the home screen starts over next time.
                            self.home.hidden();
                        }
                        self.showing_video = true;
                        dirty = true;
                    }
                    Err(err) => tracing::warn!("video upload failed: {err}"),
                }
            }
            if !self.showing_video
                && self
                    .home
                    .repaint_at()
                    .is_some_and(|at| at <= Instant::now())
            {
                dirty = true;
            }

            if dirty {
                if let Err(err) = self.render(canvas) {
                    tracing::warn!("render failed: {err}");
                }
                dirty = false;
            }
        }
    }

    /// How long to sleep for events: until the home screen wants a frame, at most
    /// [`UI_POLL_MS`].
    fn wait_ms(&self) -> u32 {
        match self.home.repaint_at() {
            Some(at) if !self.showing_video => {
                let left = at.saturating_duration_since(Instant::now()).as_millis();
                u32::try_from(left)
                    .unwrap_or(UI_POLL_MS)
                    .clamp(1, UI_POLL_MS)
            }
            _ => UI_POLL_MS,
        }
    }

    fn handle_event(&mut self, event: &Event, geometry: Geometry) -> Flow {
        if let Event::Quit { .. } = event {
            let _ = self.events.send(UiEvent::Quit);
            return Flow::Quit;
        }
        // A knob key let go, or the window losing focus, releases knob keys pressed while
        // CarPlay was on screen, even if the home screen has replaced it since. Until then
        // the home screen does not see that key, not even its repeats: Escape held to open
        // the home screen would otherwise go straight back to CarPlay.
        match *event {
            Event::KeyUp {
                keycode: Some(keycode),
                ..
            } => {
                if let Some(key) = map_nav_key(keycode)
                    && let Some(at) = self.nav_held.iter().position(|&held| held == key)
                {
                    self.nav_held.swap_remove(at);
                    let _ = self.events.send(UiEvent::Nav { key, down: false });
                    return Flow::Continue;
                }
            }
            Event::KeyDown {
                keycode: Some(keycode),
                repeat: true,
                ..
            } if map_nav_key(keycode).is_some_and(|key| self.nav_held.contains(&key)) => {
                return Flow::Continue;
            }
            Event::Window {
                win_event: WindowEvent::FocusLost,
                ..
            } => {
                for key in self.nav_held.drain(..) {
                    let _ = self.events.send(UiEvent::Nav { key, down: false });
                }
            }
            _ => {}
        }
        if !self.showing_video {
            let redraw = self.home.handle_event(event, geometry);
            let exposed = matches!(
                event,
                Event::Window {
                    win_event: WindowEvent::Exposed
                        | WindowEvent::Shown
                        | WindowEvent::Resized(..)
                        | WindowEvent::SizeChanged(..)
                        | WindowEvent::Maximized
                        | WindowEvent::Restored,
                    ..
                }
            );
            return if redraw || exposed {
                Flow::Redraw
            } else {
                Flow::Continue
            };
        }
        let (win_w, win_h) = geometry.window;
        let Some(layout) = Letterbox::fit(self.cfg.width, self.cfg.height, win_w, win_h) else {
            return Flow::Continue;
        };
        let (fw, fh) = (f64::from(win_w), f64::from(win_h));
        let touch = match *event {
            Event::Window { win_event, .. } => {
                return match win_event {
                    WindowEvent::FocusLost => {
                        for released in self.touches.release_all() {
                            let _ = self.events.send(UiEvent::Touch(released));
                        }
                        Flow::Continue
                    }
                    WindowEvent::Exposed
                    | WindowEvent::Shown
                    | WindowEvent::Resized(..)
                    | WindowEvent::SizeChanged(..)
                    | WindowEvent::Maximized
                    | WindowEvent::Restored => Flow::Redraw,
                    _ => Flow::Continue,
                };
            }
            Event::MouseButtonDown {
                which,
                mouse_btn: MouseButton::Left,
                x,
                y,
                ..
            } if which != SDL_TOUCH_MOUSEID => {
                self.touches
                    .down(Pointer::Mouse, &layout, f64::from(x), f64::from(y))
            }
            Event::MouseMotion {
                which,
                mousestate,
                x,
                y,
                ..
            } if which != SDL_TOUCH_MOUSEID && mousestate.left() => {
                self.touches
                    .motion(Pointer::Mouse, &layout, f64::from(x), f64::from(y))
            }
            Event::MouseButtonUp {
                which,
                mouse_btn: MouseButton::Left,
                x,
                y,
                ..
            } if which != SDL_TOUCH_MOUSEID => {
                self.touches
                    .up(Pointer::Mouse, &layout, f64::from(x), f64::from(y))
            }
            // Finger coordinates are normalized to the window.
            Event::FingerDown {
                touch_id,
                finger_id,
                x,
                y,
                ..
            } => self.touches.down(
                Pointer::Finger(touch_id, finger_id),
                &layout,
                f64::from(x) * fw,
                f64::from(y) * fh,
            ),
            Event::FingerMotion {
                touch_id,
                finger_id,
                x,
                y,
                ..
            } => self.touches.motion(
                Pointer::Finger(touch_id, finger_id),
                &layout,
                f64::from(x) * fw,
                f64::from(y) * fh,
            ),
            Event::FingerUp {
                touch_id,
                finger_id,
                x,
                y,
                ..
            } => self.touches.up(
                Pointer::Finger(touch_id, finger_id),
                &layout,
                f64::from(x) * fw,
                f64::from(y) * fh,
            ),
            Event::KeyDown {
                keycode: Some(keycode),
                repeat: false,
                ..
            } => {
                if let Some(key) = map_nav_key(keycode) {
                    if !self.nav_held.contains(&key) {
                        self.nav_held.push(key);
                        let _ = self.events.send(UiEvent::Nav { key, down: true });
                    }
                } else if let Some(key) = map_key(keycode) {
                    let _ = self.events.send(UiEvent::Key(key));
                }
                return Flow::Continue;
            }
            // Perhaps pressed on the home screen before CarPlay took the window.
            Event::KeyUp {
                keycode: Some(keycode),
                ..
            } => {
                self.home.key_up_hidden(keycode);
                return Flow::Continue;
            }
            _ => return Flow::Continue,
        };
        if let Some(touch) = touch {
            let _ = self.events.send(UiEvent::Touch(touch));
        }
        Flow::Continue
    }

    fn upload(&mut self, frame: &VideoFrame) -> Result<(), MediaError> {
        let picture = frame.view()?;
        let color = (picture.color_space, picture.full_range);
        let reusable = self.video.as_ref().is_some_and(|v| {
            v.width == picture.width
                && v.height == picture.height
                && v.format == picture.format
                && v.color == color
        });
        if !reusable {
            self.video = None;
            ffi::sdl::set_yuv_conversion_mode(picture.color_space, picture.full_range);
            let format = match picture.format {
                PixelFormat::Yuv420p => PixelFormatEnum::IYUV,
                PixelFormat::Nv12 => PixelFormatEnum::NV12,
            };
            let mut texture = self
                .creator
                .create_texture_streaming(format, picture.width, picture.height)
                .map_err(|e| MediaError::Sdl(format!("create video texture: {e}")))?;
            texture.set_scale_mode(ScaleMode::Linear);
            tracing::info!(
                width = picture.width,
                height = picture.height,
                format = ?picture.format,
                color_space = ?picture.color_space,
                full_range = picture.full_range,
                "video texture created"
            );
            self.video = Some(VideoTexture {
                texture,
                width: picture.width,
                height: picture.height,
                format: picture.format,
                color,
            });
        }
        let Some(video) = self.video.as_mut() else {
            return Ok(());
        };
        ffi::sdl::update_video_texture(&mut video.texture, &picture)
    }

    fn render(&mut self, canvas: &mut WindowCanvas) -> Result<(), MediaError> {
        let (out_w, out_h) = canvas.output_size().map_err(MediaError::Sdl)?;
        canvas.set_draw_color(Color::RGB(0, 0, 0));
        canvas.clear();
        if self.showing_video {
            if let (Some(video), Some(layout)) = (
                self.video.as_ref(),
                Letterbox::fit(self.cfg.width, self.cfg.height, out_w, out_h),
            ) {
                canvas
                    .copy(&video.texture, None, to_rect(layout.rect()))
                    .map_err(MediaError::Sdl)?;
            }
        } else {
            let drawn = self.home.draw(canvas);
            // Present what was drawn even if part of it failed.
            canvas.present();
            for action in drawn? {
                let _ = self.events.send(UiEvent::Home(action));
            }
            return Ok(());
        }
        canvas.present();
        Ok(())
    }
}

fn to_rect(r: PixelRect) -> Rect {
    Rect::new(r.x, r.y, r.width.max(1), r.height.max(1))
}

fn map_nav_key(keycode: Keycode) -> Option<NavKey> {
    Some(match keycode {
        Keycode::UP => NavKey::Up,
        Keycode::DOWN => NavKey::Down,
        Keycode::LEFT => NavKey::Left,
        Keycode::RIGHT => NavKey::Right,
        Keycode::PAGEUP => NavKey::RotateLeft,
        Keycode::PAGEDOWN => NavKey::RotateRight,
        Keycode::RETURN | Keycode::KP_ENTER => NavKey::Select,
        Keycode::ESCAPE | Keycode::BACKSPACE => NavKey::Back,
        _ => return None,
    })
}

fn map_key(keycode: Keycode) -> Option<Key> {
    Some(match keycode {
        Keycode::H | Keycode::HOME => Key::Home,
        Keycode::S => Key::Siri,
        Keycode::SPACE => Key::PlayPause,
        Keycode::N => Key::NextTrack,
        Keycode::P => Key::PreviousTrack,
        _ => return None,
    })
}

/// Rate-limits decode error logging.
#[derive(Debug, Default)]
struct ErrorLog {
    count: u64,
}

/// What became of the pictures of one video (one decoder), logged when it ends.
#[derive(Debug, Default)]
struct VideoStats {
    /// Pictures the decoder produced.
    pictures: u64,
    /// Pictures followed by a newer one in the same batch: frames came faster than they
    /// were decoded (a burst, or a slow decoder).
    superseded: u64,
    /// Pictures replaced before the UI showed them: the window did not draw in time.
    replaced: u64,
}

impl VideoStats {
    fn log(&mut self) {
        let stats = std::mem::take(self);
        if stats.pictures > 0 {
            tracing::info!(
                pictures = stats.pictures,
                superseded = stats.superseded,
                replaced = stats.replaced,
                "video ended"
            );
        }
    }
}

impl ErrorLog {
    fn report(&mut self, what: &str, err: &MediaError) {
        self.count += 1;
        if self.count <= 5 || self.count.is_power_of_two() {
            tracing::warn!(occurrences = self.count, "{what}: {err}");
        }
    }
}

fn video_worker(commands: &Receiver<UiCommand>, shared: &Shared, waker: &Waker) {
    let mut decoder: Option<VideoDecoder> = None;
    let mut errors = ErrorLog::default();
    let mut stats = VideoStats::default();
    while let Ok(first) = commands.recv() {
        if *shared.stopped() {
            break;
        }
        // Take everything already queued so superseded pictures are never copied out.
        let mut batch = vec![first];
        let mut disconnected = false;
        loop {
            match commands.try_recv() {
                Ok(command) => batch.push(command),
                Err(TryRecvError::Empty) => break,
                Err(TryRecvError::Disconnected) => {
                    disconnected = true;
                    break;
                }
            }
        }
        let last_frame = batch
            .iter()
            .rposition(|c| matches!(c, UiCommand::VideoFrame { .. }));
        let mut quit = disconnected;
        for (index, command) in batch.into_iter().enumerate() {
            match command {
                UiCommand::VideoConfig { codec, config } => {
                    if decoder
                        .as_ref()
                        .is_some_and(|d| d.codec() == codec && d.config() == &config[..])
                    {
                        continue;
                    }
                    stats.log();
                    decoder = match VideoDecoder::new(codec, &config) {
                        Ok(d) => {
                            tracing::info!(?codec, "video decoder opened");
                            Some(d)
                        }
                        Err(err) => {
                            errors.report("video config rejected", &err);
                            None
                        }
                    };
                }
                UiCommand::VideoFrame { data } => {
                    let Some(dec) = decoder.as_mut() else {
                        errors.report(
                            "video frame dropped",
                            &MediaError::InvalidVideo("no VideoConfig yet".to_owned()),
                        );
                        continue;
                    };
                    match dec.decode(&data).map(|picture| picture.is_some()) {
                        Ok(true) if Some(index) == last_frame => {
                            stats.pictures += 1;
                            match dec.take_picture() {
                                Ok(Some(picture)) => {
                                    let mut state = shared.lock();
                                    if state.picture.replace(picture).is_some() {
                                        state.dropped += 1;
                                        stats.replaced += 1;
                                    }
                                }
                                Ok(None) => {}
                                Err(err) => errors.report("video decode failed", &err),
                            }
                        }
                        Ok(true) => {
                            stats.pictures += 1;
                            stats.superseded += 1;
                            shared.lock().dropped += 1;
                        }
                        Ok(false) => {}
                        Err(err) => errors.report("video decode failed", &err),
                    }
                }
                UiCommand::Home(model) => shared.lock().home = Some(model),
                UiCommand::ScreenSize { width, height } => {
                    shared.lock().screen = Some((width, height));
                }
                UiCommand::ClearVideo => {
                    if let Some(dec) = decoder.as_mut() {
                        dec.flush();
                    }
                    let mut state = shared.lock();
                    state.hide_video = true;
                    state.picture = None;
                }
                UiCommand::EndVideo { keep_last_frame } => {
                    decoder = None;
                    stats.log();
                    if !keep_last_frame {
                        let mut state = shared.lock();
                        state.hide_video = true;
                        state.picture = None;
                    }
                }
                UiCommand::Quit => {
                    quit = true;
                    break;
                }
            }
        }
        if quit {
            break;
        }
        waker.wake(shared);
    }
    stats.log();
    shared.lock().quit = true;
    waker.wake(shared);
}
