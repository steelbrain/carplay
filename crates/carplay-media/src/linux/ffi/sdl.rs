//! Raw SDL calls that rust-sdl2 does not offer in the form this crate needs.
//!
//! rust-sdl2's audio types are `!Send` (its subsystem handles use non-atomic reference
//! counts), but the head unit opens audio from tokio tasks while `run_ui` owns the main
//! thread. SDL's own audio functions are thread-safe, so this module calls them directly, under
//! a process-wide gate:
//!
//! - Anything that changes SDL subsystem reference counts (`SDL_InitSubSystem`,
//!   `SDL_QuitSubSystem`, `SDL_Quit`, which rust-sdl2 calls from constructors and destructors
//!   in `run_ui`), every device open or close, and restarts of SDL's audio driver hold the gate
//!   exclusively, because SDL's reference counts are not atomic.
//! - Calls on an open device (queue, queued size, clear) hold it shared.
//! - Before `run_ui` lets SDL shut down ([`shutdown`]), every device opened here is closed and
//!   a generation counter is bumped, so a handle that outlives SDL reports
//!   [`MediaError::AudioClosed`] instead of using a stale device id. A capture device's sink
//!   is dropped then too, which closes its receiver's channel.
//! - SDL 2 stops a device it has lost (unplugged, or the sound server went away). A playback
//!   device is closed when it is next given audio, and its handle reports
//!   [`MediaError::AudioClosed`] from then on too (see [`PlaybackDevice`]). A capture device
//!   drops its sink at its next callback, closing its receiver's channel (see
//!   [`CaptureDevice`]).
//! - When a device was lost and no other opens, SDL's audio driver is restarted, again and
//!   again until one opens (see [`open_device`]): SDL 2's PulseAudio driver connects to the
//!   sound server only when it starts, and `run_ui` keeps it started. While `run_ui` holds it
//!   and no device is open, a device that does not open restarts it once. Neither happens
//!   under sdl2-compat (see [`open_device`]).

use std::ffi::{CStr, CString, c_int, c_void};
use std::ptr;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Arc, Mutex, OnceLock, PoisonError, RwLock, RwLockReadGuard, RwLockWriteGuard};
use std::time::{Duration, Instant};

use sdl2::pixels::PixelFormatEnum;
use sdl2::render::Texture;
use sdl2::sys;

use crate::MediaError;
use crate::frame::{ColorSpace, PixelFormat, VideoFrameView};

/// Wait after the first restart of SDL's audio that did not bring a device back; it doubles
/// after each further one, up to [`LONGEST_RESTART_WAIT`].
const FIRST_RESTART_WAIT: Duration = Duration::from_millis(500);
/// Longest wait between two restarts of SDL's audio while no device opens.
const LONGEST_RESTART_WAIT: Duration = Duration::from_secs(4);

struct Gate {
    /// Bumped by [`shutdown`] and by restarts; devices from an older generation are already
    /// closed.
    generation: u64,
    /// Devices opened by this module and not yet closed. Each holds one reference on SDL's
    /// audio subsystem.
    open: Vec<OpenDevice>,
    /// The audio driver SDL last opened a device with, which restarts start again: left to
    /// choose while the sound server is away, SDL may take another one (ALSA straight to the
    /// sound card, which the server then cannot have when it comes back).
    driver: Option<CString>,
    /// SDL lost a device and none has opened since (see [`open_device`]).
    outage: Option<Outage>,
}

struct OpenDevice {
    id: u32,
    /// A capture device's callback state, whose sink [`shutdown`] drops.
    capture: Option<Arc<CaptureState>>,
}

/// SDL 2 lost a device and opening one failed afterwards: most likely the sound server went
/// away (it may be restarting).
struct Outage {
    began: Instant,
    /// When the next restart may be tried; opens before then fail at once.
    next_restart: Instant,
    /// Wait after the next restart, if no device opens after it either.
    wait: Duration,
    /// Restarts tried.
    restarts: u32,
}

static GATE: RwLock<Gate> = RwLock::new(Gate {
    generation: 0,
    open: Vec::new(),
    driver: None,
    outage: None,
});

/// SDL lost a device since a device last opened (set by the device that finds out).
static LOST: AtomicBool = AtomicBool::new(false);

fn write_gate() -> RwLockWriteGuard<'static, Gate> {
    GATE.write().unwrap_or_else(PoisonError::into_inner)
}

fn read_gate() -> RwLockReadGuard<'static, Gate> {
    GATE.read().unwrap_or_else(PoisonError::into_inner)
}

/// Runs `f`, which may initialize SDL or its subsystems, while no audio call is in flight.
pub(crate) fn exclusive<R>(f: impl FnOnce() -> R) -> R {
    let _gate = write_gate();
    f()
}

/// Runs `f`, which shuts SDL down (drops the last rust-sdl2 context), after closing every
/// audio device opened through this module.
pub(crate) fn shutdown<R>(f: impl FnOnce() -> R) -> R {
    let mut gate = write_gate();
    // SDL is still initialized: `f` has not run yet.
    close_all(&mut gate);
    f()
}

/// Closes every device opened here (a capture device's sink is dropped too, which closes the
/// channel it feeds) and bumps the generation, so their handles report closed. The caller
/// holds the gate exclusively, and SDL is initialized.
fn close_all(gate: &mut Gate) {
    for device in std::mem::take(&mut gate.open) {
        // SAFETY: the device was opened by this module and is still open (devices leave
        // `open` when closed), and SDL is initialized (the caller's promise). The exclusive
        // gate keeps every other thread out of SDL's audio API meanwhile. Each open device
        // holds one audio subsystem reference, released here.
        unsafe {
            sys::SDL_CloseAudioDevice(device.id);
            sys::SDL_QuitSubSystem(sys::SDL_INIT_AUDIO);
        }
        // No callback runs any more, so capture has ended: dropping the sink closes the
        // channel it feeds, and its receiver learns that no more audio comes.
        if let Some(capture) = device.capture {
            drop(
                capture
                    .sink
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .take(),
            );
        }
    }
    gate.generation += 1;
}

/// SDL's error message for the calling thread.
pub(crate) fn sdl_error() -> String {
    // SAFETY: SDL_GetError has no preconditions and returns a pointer to a NUL-terminated,
    // thread-local buffer.
    let message = unsafe { sys::SDL_GetError() };
    if message.is_null() {
        return "unknown SDL error".to_owned();
    }
    // SAFETY: non-null and NUL-terminated (see above); copied before any other SDL call.
    unsafe { CStr::from_ptr(message) }
        .to_string_lossy()
        .into_owned()
}

/// Sample type of a device: playback uses 32-bit float, capture 16-bit integers.
#[derive(Debug, Clone, Copy)]
enum SampleType {
    S16,
    F32,
}

fn audio_spec(
    sample_rate: u32,
    channels: u8,
    buffer_frames: u16,
    sample_type: SampleType,
    callback: sys::SDL_AudioCallback,
    userdata: *mut c_void,
) -> Result<sys::SDL_AudioSpec, MediaError> {
    let freq = c_int::try_from(sample_rate)
        .map_err(|_| MediaError::InvalidAudioFormat(format!("sample rate {sample_rate}")))?;
    let raw = match sample_type {
        SampleType::S16 => sys::AUDIO_S16SYS,
        SampleType::F32 => sys::AUDIO_F32SYS,
    };
    let format = u16::try_from(raw)
        .map_err(|_| MediaError::Sdl("audio format does not fit SDL_AudioFormat".to_owned()))?;
    Ok(sys::SDL_AudioSpec {
        freq,
        format,
        channels,
        silence: 0,
        samples: buffer_frames,
        padding: 0,
        size: 0,
        callback,
        userdata,
    })
}

/// Why a device did not open.
#[derive(Debug)]
pub(crate) struct OpenError {
    pub(crate) error: MediaError,
    /// SDL lost its devices and has not opened one since (see [`open_device`]): trying again
    /// later may work, once the sound server is back.
    pub(crate) outage: bool,
}

impl From<MediaError> for OpenError {
    fn from(error: MediaError) -> Self {
        Self {
            error,
            outage: false,
        }
    }
}

/// Opens the default device (a capture device when given its callback state) with one
/// reference on SDL's audio subsystem, starts it and registers it. The caller holds the gate
/// exclusively.
///
/// If SDL's audio does not start or the device does not open after SDL 2 lost a device (see
/// [`lost`]), an outage begins: the sound server most likely went away, and SDL 2's
/// PulseAudio driver connects to it only when SDL's audio starts, which `run_ui` keeps
/// started. Until a device opens again, each open restarts SDL's audio driver first (see
/// [`restart`]), at most once per wait, which doubles from [`FIRST_RESTART_WAIT`] to
/// [`LONGEST_RESTART_WAIT`]; opens in between fail at once.
///
/// If the device does not open while `run_ui` holds SDL's audio and no device opened here is
/// open, no device was there to find out that the sound server went away since SDL's audio
/// started: SDL's audio is restarted once, and the device tried again.
///
/// Both are SDL 2's alone ([`stops_lost_devices`]). Under sdl2-compat no device is ever found
/// lost, and SDL's audio is never restarted, because a restart there is not safe:
/// sdl2-compat's `SDL_AudioInit` quits SDL 3's audio whatever its reference counts (taking
/// `run_ui`'s reference too) and starts it again, here, while `run_ui` pumps events on the main
/// thread; SDL 3's event pump reads SDL 3's audio state and takes its lock
/// (`SDL_UpdateAudio`, from `SDL_PumpEventMaintenance`), and `SDL_QuitAudio` destroys that
/// lock. SDL 2's event pump does not touch audio. So under sdl2-compat a sound server restart
/// while the window is up and no device is open leaves SDL 3's PulseAudio driver on the old
/// server, and every later open fails, until the receiver restarts. (SDL 3's PulseAudio
/// driver, 3.2.10 and 3.4.18 alike, connects only when SDL's audio starts, as SDL 2's does.)
/// The same race remains in one case, left as it is: if SDL 3's audio did not start with the
/// window (none of its drivers worked: no sound server and no ALSA library), a device opened
/// while the window is up starts it here, and its close quits it.
fn open_device(
    gate: &mut Gate,
    capture: Option<Arc<CaptureState>>,
    desired: &sys::SDL_AudioSpec,
) -> Result<u32, OpenError> {
    let kind = if capture.is_some() {
        "capture"
    } else {
        "playback"
    };
    let now = Instant::now();
    let opened = if gate.outage.as_ref().is_some_and(|o| now < o.next_restart) {
        Err("waiting for SDL's audio to come back".to_owned())
    } else {
        // Whether SDL's audio ran before this open (left false under sdl2-compat, where SDL's
        // audio is never restarted: see above).
        // SAFETY: SDL_WasInit only reads SDL's subsystem reference counts, which the exclusive
        // gate keeps every other thread from changing.
        let started = stops_lost_devices() && unsafe { sys::SDL_WasInit(sys::SDL_INIT_AUDIO) } != 0;
        match try_open(gate, capture.is_some(), desired, now, false) {
            Err(message) if gate.outage.is_none() && lost(gate) => {
                tracing::warn!(
                    %message,
                    "SDL lost its audio devices and opens no other (the sound server went \
                     away?); restarting SDL's audio until one opens"
                );
                gate.outage = Some(Outage {
                    began: now,
                    next_restart: now,
                    wait: FIRST_RESTART_WAIT,
                    restarts: 0,
                });
                try_open(gate, capture.is_some(), desired, now, false)
            }
            // SDL's audio ran with no device opened here open: `run_ui` holds it.
            Err(message) if gate.outage.is_none() && started && gate.open.is_empty() => {
                tracing::debug!(%message, "no device opens; restarting SDL's audio once");
                let opened = try_open(gate, capture.is_some(), desired, now, true);
                if opened.is_ok() {
                    tracing::info!(
                        "SDL's audio restarted: no device opened on it (the sound server \
                         restarted?)"
                    );
                }
                opened
            }
            opened => opened,
        }
    };
    let id = opened.map_err(|message| OpenError {
        error: MediaError::Sdl(format!("open {kind} device: {message}")),
        outage: gate.outage.is_some(),
    })?;
    LOST.store(false, Ordering::Release);
    gate.driver = current_driver();
    if let Some(outage) = gate.outage.take() {
        tracing::info!(
            restarts = outage.restarts,
            after = ?outage.began.elapsed(),
            "SDL's audio is back"
        );
    }
    if let Some(capture) = &capture {
        // Before SDL first calls back: it does not while the device is paused.
        capture.id.store(id, Ordering::Release);
    }
    // SAFETY: `id` is an open device; unpausing starts playback (or capture callbacks).
    unsafe { sys::SDL_PauseAudioDevice(id, 0) };
    gate.open.push(OpenDevice { id, capture });
    Ok(id)
}

/// One try at a device: takes a reference on SDL's audio subsystem (which starts SDL's audio
/// if nothing holds it), restarts SDL's audio driver during an outage (scheduling the next
/// restart) or when asked to, and opens the default device. The reference is released again
/// if no device opens. The caller holds the gate exclusively.
fn try_open(
    gate: &mut Gate,
    capture: bool,
    desired: &sys::SDL_AudioSpec,
    now: Instant,
    restart_first: bool,
) -> Result<u32, String> {
    if let Some(outage) = gate.outage.as_mut() {
        outage.restarts += 1;
        outage.next_restart = now + outage.wait;
        outage.wait = (outage.wait * 2).min(LONGEST_RESTART_WAIT);
    }
    // SAFETY: SDL_InitSubSystem may run on any thread for the audio subsystem on Linux (only
    // video must be initialized on the main thread); the exclusive gate serializes it with
    // every other reference count change made by this crate.
    if unsafe { sys::SDL_InitSubSystem(sys::SDL_INIT_AUDIO) } != 0 {
        return Err(format!("audio init: {}", sdl_error()));
    }
    let opened = if restart_first || gate.outage.is_some() {
        restart(gate).and_then(|()| open_default(capture, desired))
    } else {
        open_default(capture, desired)
    };
    if opened.is_err() {
        // SAFETY: releases the reference taken above, still under the exclusive gate.
        unsafe { sys::SDL_QuitSubSystem(sys::SDL_INIT_AUDIO) };
    }
    opened
}

/// Restarts SDL's audio driver (the one that last opened a device, else SDL's choice), so that
/// it connects to the sound server afresh, unless a device opened here still plays: the
/// driver works then, and a restart would cut that device off. The devices opened here, all
/// lost, are closed first, as in [`shutdown`]. The caller holds the gate exclusively and one
/// audio subsystem reference, which keeps the subsystem initialized while the devices'
/// references go.
fn restart(gate: &mut Gate) -> Result<(), String> {
    if !gate.open.iter().all(|device| stopped(device.id)) {
        tracing::debug!("an audio device still plays; SDL's audio not restarted");
        return Ok(());
    }
    close_all(gate);
    let driver = gate.driver.as_deref();
    let name = driver.map_or(ptr::null(), CStr::as_ptr);
    // SAFETY: `name` is null or a NUL-terminated driver name that lives across the call. No
    // device opened here is open any more, so SDL_AudioInit (which quits the running driver
    // first) stops no callback this crate relies on, and the exclusive gate keeps every
    // other thread out of SDL's audio API. The caller's subsystem reference keeps SDL's
    // count of the audio subsystem above zero, so SDL_QuitSubSystem and SDL_Quit later quit
    // the driver started here.
    if unsafe { sys::SDL_AudioInit(name) } == 0 {
        tracing::debug!(driver = ?driver, "SDL's audio restarted");
        Ok(())
    } else {
        Err(format!("restart SDL's audio: {}", sdl_error()))
    }
}

/// Whether SDL stopped a device opened here. The device is open (it is in the gate's `open`),
/// and the caller holds the gate.
fn stopped(id: u32) -> bool {
    // SAFETY: the device is open and SDL initialized (the device holds a reference on SDL's
    // audio); SDL_GetAudioDeviceStatus is a thread-safe query.
    let status = unsafe { sys::SDL_GetAudioDeviceStatus(id) };
    status == sys::SDL_AudioStatus::SDL_AUDIO_STOPPED
}

/// Whether SDL 2 lost a device since a device last opened: one found out ([`LOST`]), or one
/// still open here is stopped, which an output with nothing to play finds out only when it
/// is next given audio. `open_device` unpaused every device and nothing pauses one, so
/// stopped means lost. The caller holds the gate exclusively.
fn lost(gate: &Gate) -> bool {
    LOST.load(Ordering::Acquire)
        || (stops_lost_devices() && gate.open.iter().any(|device| stopped(device.id)))
}

/// Opens SDL's default device; SDL's error if it does not open. SDL's audio is initialized.
fn open_default(capture: bool, desired: &sys::SDL_AudioSpec) -> Result<u32, String> {
    let mut obtained = *desired;
    // SAFETY: `desired` and `obtained` are valid SDL_AudioSpec values; a null device name
    // selects the default device; allowed_changes = 0 makes SDL convert to the requested
    // format. A callback's userdata must outlive the device, which CaptureDevice guarantees.
    let id = unsafe {
        sys::SDL_OpenAudioDevice(
            ptr::null(),
            c_int::from(capture),
            desired,
            &raw mut obtained,
            0,
        )
    };
    if id == 0 { Err(sdl_error()) } else { Ok(id) }
}

/// The name of SDL's running audio driver, if one runs.
fn current_driver() -> Option<CString> {
    // SAFETY: SDL_GetCurrentAudioDriver has no preconditions; it returns null or one of SDL's
    // static driver names.
    let name = unsafe { sys::SDL_GetCurrentAudioDriver() };
    if name.is_null() {
        return None;
    }
    // SAFETY: non-null, so a static NUL-terminated string (see above).
    Some(unsafe { CStr::from_ptr(name) }.to_owned())
}

/// Closes a device unless [`shutdown`] or a restart already did.
fn close_device(id: u32, generation: u64) {
    let mut gate = write_gate();
    if gate.generation != generation {
        return;
    }
    let Some(index) = gate.open.iter().position(|open| open.id == id) else {
        return;
    };
    gate.open.swap_remove(index);
    // SAFETY: `id` was in `open`, so it is open and SDL is initialized; the exclusive gate keeps
    // other threads out. Releases the subsystem reference taken in `open_device`.
    unsafe {
        sys::SDL_CloseAudioDevice(id);
        sys::SDL_QuitSubSystem(sys::SDL_INIT_AUDIO);
    }
}

/// Whether the SDL in use stops a device it has lost: SDL 2 itself, not sdl2-compat over SDL
/// 3 (which reports versions 2.x.50 and up, and moves the audio of a lost default device to
/// the next default device by itself).
fn stops_lost_devices() -> bool {
    static SDL2: OnceLock<bool> = OnceLock::new();
    *SDL2.get_or_init(|| sdl2::version::version().patch < 50)
}

/// A playback device fed with `SDL_QueueAudio` (interleaved native-endian `f32`).
///
/// SDL 2 stops a device it has lost (unplugged, or the sound server went away) and from then
/// on plays nothing it is given; the device has to be closed and another opened. [`queue`]
/// notices, closes the device at once (so a new one can take the hardware) and reports
/// [`MediaError::AudioClosed`] from then on, as after [`shutdown`].
///
/// [`queue`]: PlaybackDevice::queue
#[derive(Debug)]
pub(crate) struct PlaybackDevice {
    id: u32,
    generation: u64,
    /// SDL lost the device, and it was closed.
    lost: bool,
}

impl PlaybackDevice {
    /// Bytes per queued sample (`f32`).
    pub(crate) const BYTES_PER_SAMPLE: u64 = 4;

    pub(crate) fn open(
        sample_rate: u32,
        channels: u8,
        buffer_frames: u16,
    ) -> Result<Self, OpenError> {
        let desired = audio_spec(
            sample_rate,
            channels,
            buffer_frames,
            SampleType::F32,
            None,
            ptr::null_mut(),
        )?;
        let mut gate = write_gate();
        let id = open_device(&mut gate, None, &desired)?;
        Ok(Self {
            id,
            generation: gate.generation,
            lost: false,
        })
    }

    /// The shared gate, if this device is still open.
    fn live(&self) -> Result<RwLockReadGuard<'static, Gate>, MediaError> {
        let gate = read_gate();
        if gate.generation == self.generation && !self.lost {
            Ok(gate)
        } else {
            Err(MediaError::AudioClosed)
        }
    }

    pub(crate) fn queue(&mut self, samples: &[f32]) -> Result<(), MediaError> {
        if samples.is_empty() {
            return Ok(());
        }
        let len = u32::try_from(size_of_val(samples))
            .map_err(|_| MediaError::Sdl("audio chunk larger than 4 GiB".to_owned()))?;
        let gate = self.live()?;
        // SAFETY: the device is open and SDL initialized (same generation and not lost,
        // checked under the shared gate that close and shutdown need exclusively);
        // SDL_GetAudioDeviceStatus is a thread-safe query that returns one of the three
        // SDL_AudioStatus values.
        let stopped = stops_lost_devices()
            && unsafe { sys::SDL_GetAudioDeviceStatus(self.id) }
                == sys::SDL_AudioStatus::SDL_AUDIO_STOPPED;
        // `open_device` unpaused the device and nothing pauses it, so stopped means lost.
        if stopped {
            drop(gate);
            tracing::warn!(
                device = self.id,
                "SDL lost the audio device (unplugged, or the sound server went away); closed it"
            );
            LOST.store(true, Ordering::Release);
            close_device(self.id, self.generation);
            // The id is free for SDL to give to another device now: never use it again.
            self.lost = true;
            return Err(MediaError::AudioClosed);
        }
        // SAFETY: as above, the device is open and SDL initialized. `samples` is valid for
        // `len` bytes and SDL copies it before returning; SDL_QueueAudio is thread-safe.
        let ret = unsafe { sys::SDL_QueueAudio(self.id, samples.as_ptr().cast::<c_void>(), len) };
        if ret == 0 {
            Ok(())
        } else {
            Err(MediaError::Sdl(format!("queue audio: {}", sdl_error())))
        }
    }

    /// Bytes queued and not yet played (0 once the device is closed).
    pub(crate) fn queued_bytes(&self) -> u32 {
        let Ok(_gate) = self.live() else { return 0 };
        // SAFETY: open device, live SDL (see `queue`); thread-safe query.
        unsafe { sys::SDL_GetQueuedAudioSize(self.id) }
    }

    /// Drops everything queued.
    pub(crate) fn clear(&self) {
        let Ok(_gate) = self.live() else { return };
        // SAFETY: open device, live SDL (see `queue`); thread-safe.
        unsafe { sys::SDL_ClearQueuedAudio(self.id) };
    }
}

impl Drop for PlaybackDevice {
    fn drop(&mut self) {
        if !self.lost {
            close_device(self.id, self.generation);
        }
    }
}

/// Receives captured audio bytes (interleaved native-endian `i16`) on SDL's audio thread.
pub(crate) type CaptureSink = Box<dyn FnMut(&[u8]) + Send>;

/// What SDL's capture callback reaches through its userdata pointer.
struct CaptureState {
    /// `None` once the device is closed or lost.
    sink: Mutex<Option<CaptureSink>>,
    /// The device's id, set before SDL first calls back.
    id: AtomicU32,
    /// SDL stops lost devices ([`stops_lost_devices`]): the callback watches for that.
    watch_lost: bool,
}

/// A capture device delivering audio to a [`CaptureSink`] from SDL's audio thread. The sink
/// is dropped when the device closes (when this handle is dropped, or in [`shutdown`] or a
/// restart of SDL's audio) and when SDL 2 has lost the device: SDL 2 goes on calling back a
/// capture device it has lost, with silence, so the callback checks the device's status.
pub(crate) struct CaptureDevice {
    id: u32,
    generation: u64,
    /// Shared with SDL's callback (as its userdata pointer) while the device is open, and
    /// with the gate's record of open devices.
    _state: Arc<CaptureState>,
}

impl std::fmt::Debug for CaptureDevice {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CaptureDevice")
            .field("id", &self.id)
            .finish_non_exhaustive()
    }
}

impl CaptureDevice {
    /// Opens the default capture device. If it does not open, the sink comes back with the
    /// error, unused.
    pub(crate) fn open(
        sample_rate: u32,
        channels: u8,
        buffer_frames: u16,
        sink: CaptureSink,
    ) -> Result<Self, (OpenError, Option<CaptureSink>)> {
        let state = Arc::new(CaptureState {
            sink: Mutex::new(Some(sink)),
            id: AtomicU32::new(0),
            watch_lost: stops_lost_devices(),
        });
        let opened = audio_spec(
            sample_rate,
            channels,
            buffer_frames,
            SampleType::S16,
            Some(capture_callback),
            Arc::as_ptr(&state).cast_mut().cast::<c_void>(),
        )
        .map_err(OpenError::from)
        .and_then(|desired| {
            let mut gate = write_gate();
            let id = open_device(&mut gate, Some(Arc::clone(&state)), &desired)?;
            Ok((id, gate.generation))
        });
        match opened {
            Ok((id, generation)) => Ok(Self {
                id,
                generation,
                _state: state,
            }),
            // No device, so SDL never called back and nothing else took the sink.
            Err(err) => Err((
                err,
                state
                    .sink
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .take(),
            )),
        }
    }
}

impl Drop for CaptureDevice {
    fn drop(&mut self) {
        // Closed here, or earlier by `shutdown` or a restart (generation changed).
        // SDL_CloseAudioDevice waits for a running callback and never calls it again, so SDL
        // no longer uses `_state` when this handle lets go of it, after this.
        close_device(self.id, self.generation);
    }
}

/// SDL capture callback: hands the captured bytes to the device's sink, or drops the sink
/// once SDL 2 has lost the device.
unsafe extern "C" fn capture_callback(userdata: *mut c_void, stream: *mut u8, len: c_int) {
    let Ok(len) = usize::try_from(len) else {
        return;
    };
    if userdata.is_null() || stream.is_null() || len == 0 {
        return;
    }
    // SAFETY: `userdata` is the CaptureState given to SDL_OpenAudioDevice, which its
    // CaptureDevice keeps alive (it holds an Arc) until the device is closed (see its Drop).
    let state = unsafe { &*userdata.cast::<CaptureState>() };
    let mut sink = state.sink.lock().unwrap_or_else(PoisonError::into_inner);
    if sink.is_none() {
        return;
    }
    if state.watch_lost {
        let id = state.id.load(Ordering::Acquire);
        // SAFETY: `id` is this device's (stored before SDL first called back), and the device
        // stays open while its callback runs: closing it (SDL_CloseAudioDevice, or
        // SDL_AudioInit/SDL_AudioQuit, which close every device) takes the device's lock,
        // which SDL holds around each callback, and then waits for the device's thread.
        // SDL_GetAudioDeviceStatus only reads SDL's table of open devices and the device's
        // flags; it takes no lock.
        let status = unsafe { sys::SDL_GetAudioDeviceStatus(id) };
        // `open_device` unpaused the device and nothing pauses it, so stopped means lost.
        if status == sys::SDL_AudioStatus::SDL_AUDIO_STOPPED {
            LOST.store(true, Ordering::Release);
            // Closes the channel the sink feeds: its receiver opens the microphone again.
            *sink = None;
            tracing::warn!(
                device = id,
                "SDL lost the capture device (unplugged, or the sound server went away); \
                 its chunk channel is closed"
            );
            return;
        }
    }
    // SAFETY: SDL passes `len` readable bytes of captured audio, valid during the callback.
    let data = unsafe { std::slice::from_raw_parts(stream, len) };
    if let Some(sink) = sink.as_mut() {
        sink(data);
    }
}

/// Selects SDL's YUV to RGB matrix for textures created afterwards.
pub(crate) fn set_yuv_conversion_mode(color_space: ColorSpace, full_range: bool) {
    use sys::SDL_YUV_CONVERSION_MODE as Mode;
    let mode = match (full_range, color_space) {
        (true, _) => Mode::SDL_YUV_CONVERSION_JPEG,
        (false, ColorSpace::Bt601) => Mode::SDL_YUV_CONVERSION_BT601,
        (false, ColorSpace::Bt709) => Mode::SDL_YUV_CONVERSION_BT709,
        (false, ColorSpace::Unspecified) => Mode::SDL_YUV_CONVERSION_AUTOMATIC,
    };
    // SAFETY: SDL_SetYUVConversionMode only stores a global setting; it has no preconditions.
    unsafe { sys::SDL_SetYUVConversionMode(mode) };
}

/// Uploads a decoded picture, straight from its planes, to a streaming texture of its size
/// and layout (IYUV for [`PixelFormat::Yuv420p`], NV12 for [`PixelFormat::Nv12`]).
/// rust-sdl2's `Texture::update_yuv` wants planes padded to whole rows of their pitch, and it
/// has no NV12 counterpart.
pub(crate) fn update_video_texture(
    texture: &mut Texture<'_>,
    picture: &VideoFrameView<'_>,
) -> Result<(), MediaError> {
    let query = texture.query();
    let format = match picture.format {
        PixelFormat::Yuv420p => PixelFormatEnum::IYUV,
        PixelFormat::Nv12 => PixelFormatEnum::NV12,
    };
    if (query.width, query.height, query.format) != (picture.width, picture.height, format) {
        return Err(MediaError::Sdl(format!(
            "a {}x{} {:?} picture for a {}x{} {:?} texture",
            picture.width, picture.height, format, query.width, query.height, query.format
        )));
    }
    let pitch = |plane: usize| {
        c_int::try_from(picture.strides[plane])
            .map_err(|_| MediaError::Sdl(format!("plane {plane} pitch too large")))
    };
    let [y, u, v] = picture.planes;
    let (y_pitch, u_pitch, v_pitch) = (pitch(0)?, pitch(1)?, pitch(2)?);
    let ret = match picture.format {
        // SAFETY: `texture` is a live texture of the picture's size and layout (checked above),
        // updated whole (no rectangle). SDL then reads, from each plane, the rows that
        // `plane_size` gives (W bytes by H rows for Y; (W+1)/2 by (H+1)/2 for U and V; for
        // NV12's UV plane, 2 * ((W+1)/2) by (H+1)/2) at the plane's pitch, so (rows - 1) *
        // pitch + row bytes from its start: exactly the length of each plane slice of the
        // view, which stays borrowed for the call.
        PixelFormat::Yuv420p => unsafe {
            sys::SDL_UpdateYUVTexture(
                texture.raw(),
                ptr::null(),
                y.as_ptr(),
                y_pitch,
                u.as_ptr(),
                u_pitch,
                v.as_ptr(),
                v_pitch,
            )
        },
        // SAFETY: as above.
        PixelFormat::Nv12 => unsafe {
            sys::SDL_UpdateNVTexture(
                texture.raw(),
                ptr::null(),
                y.as_ptr(),
                y_pitch,
                u.as_ptr(),
                u_pitch,
            )
        },
    };
    if ret == 0 {
        Ok(())
    } else {
        Err(MediaError::Sdl(format!(
            "update video texture: {}",
            sdl_error()
        )))
    }
}

/// Registers one SDL user event type (used to wake the UI thread).
pub(crate) fn register_user_event(_events: &sdl2::EventSubsystem) -> Result<u32, MediaError> {
    // SAFETY: SDL_RegisterEvents needs an initialized event subsystem, which the borrowed
    // EventSubsystem guarantees; it is thread-safe and has no other preconditions.
    let id = unsafe { sys::SDL_RegisterEvents(1) };
    if id == u32::MAX {
        Err(MediaError::Sdl("no SDL user event types left".to_owned()))
    } else {
        Ok(id)
    }
}
