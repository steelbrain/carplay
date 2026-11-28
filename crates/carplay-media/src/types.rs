//! Messages exchanged with the UI thread and the microphone.

use bytes::Bytes;
use carplay_ui::{HomeAction, HomeModel};

use crate::MediaError;

/// A chunk of microphone audio from [`AudioInput`](crate::AudioInput).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CaptureChunk {
    /// Interleaved 16-bit samples: the chunk's frames times the channels.
    pub samples: Vec<i16>,
    /// Chunks dropped just before this one because the receiver had fallen behind: audio
    /// missing between the previous chunk and this one.
    pub dropped_before: u32,
}

/// Largest accepted video dimension. Touch coordinates are `u16`, and no CarPlay screen comes
/// near this.
pub const MAX_DIMENSION: u32 = 8192;

/// Window and screen settings for [`run_ui`](crate::run_ui).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UiConfig {
    /// Width of the CarPlay screen in pixels (the video resolution), e.g. 800, 1280, 1920.
    pub width: u32,
    /// Height of the CarPlay screen in pixels, e.g. 480, 720.
    pub height: u32,
    /// Start fullscreen (desktop resolution; the video is letterboxed). Under the KMS/DRM
    /// driver every window is fullscreen regardless.
    pub fullscreen: bool,
    /// A window without the desktop's frame (title bar and borders); with `fullscreen`, it
    /// stays without one if the desktop takes it out of fullscreen.
    pub borderless: bool,
    /// Window title.
    pub title: String,
}

impl Default for UiConfig {
    fn default() -> Self {
        Self {
            width: 800,
            height: 480,
            fullscreen: false,
            borderless: false,
            title: "CarPlay".to_owned(),
        }
    }
}

impl UiConfig {
    /// Checks that the dimensions are usable.
    pub fn validate(&self) -> Result<(), MediaError> {
        if self.width == 0 || self.height == 0 {
            return Err(MediaError::InvalidConfig(format!(
                "screen size {}x{} has a zero dimension",
                self.width, self.height
            )));
        }
        if self.width > MAX_DIMENSION || self.height > MAX_DIMENSION {
            return Err(MediaError::InvalidConfig(format!(
                "screen size {}x{} exceeds {MAX_DIMENSION}",
                self.width, self.height
            )));
        }
        Ok(())
    }

    /// The window's starting size on a desktop whose usable area is `usable` (in the units
    /// the window's size is given in): the CarPlay screen size scaled up by the largest
    /// quarter step that keeps the window within half the width and 60% of the height, and
    /// never scaled down. On a high-resolution screen an 800 x 480 window would otherwise
    /// start a fifth of the width across; the home screen scales with the window, and the
    /// video is scaled to fit it.
    pub fn starting_window_size(&self, usable: Option<(u32, u32)>) -> (u32, u32) {
        let (width, height) = (self.width.max(1), self.height.max(1));
        let Some((usable_width, usable_height)) = usable else {
            return (width, height);
        };
        // Quarters: how many times a quarter of the screen size fits.
        let quarters = (u64::from(usable_width) * 2 / u64::from(width))
            .min(u64::from(usable_height) * 12 / 5 / u64::from(height))
            .max(4);
        let scale = |side: u32| {
            u32::try_from(u64::from(side) * quarters / 4)
                .unwrap_or(MAX_DIMENSION)
                .min(MAX_DIMENSION)
        };
        (scale(width), scale(height))
    }
}

/// Video codec of the screen stream.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum VideoCodec {
    /// H.264; the configuration record is an AVCDecoderConfigurationRecord (`avcC`).
    H264,
    /// HEVC; the configuration record is an HEVCDecoderConfigurationRecord (`hvcC`).
    Hevc,
}

impl VideoCodec {
    /// Parses a configuration record for this codec and returns the size of the NAL unit
    /// length prefix its access units use.
    pub fn nal_length_size(self, config: &[u8]) -> Result<u8, MediaError> {
        match self {
            Self::H264 => Ok(crate::h264::AvcDecoderConfig::parse(config)?.nal_length_size),
            Self::Hevc => Ok(crate::hevc::HevcDecoderConfig::parse(config)?.nal_length_size),
        }
    }
}

/// A command for the UI thread, sent from async code.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum UiCommand {
    /// Start (or restart) the screen stream. Sending the same codec and record again keeps the
    /// current decoder; anything else replaces it.
    VideoConfig {
        /// Which codec `config` describes.
        codec: VideoCodec,
        /// The decoder configuration record: `avcC` (ISO/IEC 14496-15, 5.3.3.1) for H.264,
        /// `hvcC` (8.3.3.1) for HEVC.
        config: Bytes,
    },
    /// One access unit: NAL units each prefixed by a big-endian length whose size comes from
    /// the last `VideoConfig` (4 bytes for CarPlay).
    VideoFrame {
        /// The length-prefixed NAL units of one picture.
        data: Bytes,
    },
    /// What the home screen shows while there is no video (waiting, pairing, paired phones,
    /// settings, problems). The window keeps the last model; send a new one when it changes.
    Home(Box<HomeModel>),
    /// The CarPlay screen size changed (touches are mapped and video is placed for it).
    ScreenSize {
        /// Width in pixels.
        width: u32,
        /// Height in pixels.
        height: u32,
    },
    /// Stop showing video and go back to the home screen. The decoder is flushed but kept, so
    /// frames sent afterwards are shown again.
    ClearVideo,
    /// The video session ended: the decoder is dropped (the next stream needs a new
    /// `VideoConfig`). With `keep_last_frame` the last picture stays on screen until new video
    /// or `ClearVideo` arrives; without it the home screen is shown.
    EndVideo {
        /// Keep showing the last decoded picture.
        keep_last_frame: bool,
    },
    /// Close the window and make `run_ui` return.
    Quit,
}

/// What the window found out about the screen when it opened.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ScreenInfo {
    /// A touchscreen is attached.
    pub touchscreen: bool,
    /// No desktop session: SDL draws straight to the screen (KMS/DRM), so the window
    /// fills it.
    pub console: bool,
    /// The screen's resolution, if SDL could read it.
    pub resolution: Option<(u32, u32)>,
}

static SCREEN: std::sync::OnceLock<ScreenInfo> = std::sync::OnceLock::new();

/// What the window found out about the screen, once it has opened (`None` before that,
/// and when running without a window).
pub fn screen_info() -> Option<ScreenInfo> {
    SCREEN.get().copied()
}

/// Records what the window found (the first window only).
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
pub(crate) fn set_screen_info(info: ScreenInfo) {
    let _ = SCREEN.set(info);
}

/// A touch point in CarPlay screen pixels.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct TouchEvent {
    /// Finger slot, 0 or 1. Slot 0 is the first finger down (or the mouse).
    pub finger: u8,
    /// Horizontal position, `0..UiConfig::width`.
    pub x: u16,
    /// Vertical position, `0..UiConfig::height`.
    pub y: u16,
    /// `true` while the finger touches the screen (press and move), `false` on release.
    pub down: bool,
}

/// Buttons pressed while CarPlay is on screen, sent once per key press (no repeats). The
/// arrows, Enter and Escape play CarPlay's knob instead ([`NavKey`]). On the home screen keys
/// move the focus.
///
/// | Key | Keyboard |
/// | --- | --- |
/// | `Home` | `H`, `Home` |
/// | `Siri` | `S` |
/// | `PlayPause` | `Space` |
/// | `NextTrack` | `N` |
/// | `PreviousTrack` | `P` |
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum Key {
    /// Go to the CarPlay home screen.
    Home,
    /// Back / dismiss (the preview page's button; the window sends [`NavKey::Back`]).
    Back,
    /// Voice assistant button.
    Siri,
    /// Play or pause media.
    PlayPause,
    /// Next track.
    NextTrack,
    /// Previous track.
    PreviousTrack,
}

/// A key that plays CarPlay's rotary knob while CarPlay is on screen, sent on press and on
/// release so the receiver can time holds and repeats (`carplay_airplay::knob`). SDL's own
/// key repeats are not sent.
///
/// | Key | Keyboard |
/// | --- | --- |
/// | `Up`, `Down`, `Left`, `Right` | arrow keys |
/// | `RotateLeft`, `RotateRight` | `Page Up`, `Page Down` |
/// | `Select` | `Enter`, keypad `Enter` |
/// | `Back` | `Escape`, `Backspace` |
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum NavKey {
    /// Nudge up.
    Up,
    /// Nudge down.
    Down,
    /// Rotate counter-clockwise (or nudge left, by the receiver's choice).
    Left,
    /// Rotate clockwise (or nudge right).
    Right,
    /// Rotate one step counter-clockwise.
    RotateLeft,
    /// Rotate one step clockwise.
    RotateRight,
    /// Press the knob.
    Select,
    /// Back; held, the receiver's own screen.
    Back,
}

/// An event from the UI thread.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum UiEvent {
    /// A touch on CarPlay (or emulated touch from the mouse), already mapped into screen
    /// pixels. Touches still held when the video goes away or the window loses focus are
    /// reported released then.
    Touch(TouchEvent),
    /// A test key was pressed while CarPlay was on screen.
    Key(Key),
    /// A knob key went down (`down`) or up while CarPlay was on screen.
    Nav {
        /// Which key.
        key: NavKey,
        /// Pressed (`true`) or released.
        down: bool,
    },
    /// The user asked for something on the home screen.
    Home(HomeAction),
    /// The user closed the window; `run_ui` returns right after sending this.
    Quit,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_window_starts_bigger_on_a_big_screen() {
        let ui = UiConfig::default();
        // No desktop size known, or an ordinary screen: the CarPlay size.
        assert_eq!(ui.starting_window_size(None), (800, 480));
        assert_eq!(ui.starting_window_size(Some((1920, 1040))), (800, 480));
        assert_eq!(ui.starting_window_size(Some((1280, 720))), (800, 480));
        // Never smaller than the CarPlay size.
        assert_eq!(ui.starting_window_size(Some((1024, 600))), (800, 480));
        // 2560 x 1440: one and a half times.
        assert_eq!(ui.starting_window_size(Some((2560, 1400))), (1200, 720));
        // A 3840 x 2400 laptop panel (seen through XWayland without scaling): 2.25 times.
        assert_eq!(ui.starting_window_size(Some((3840, 2340))), (1800, 1080));
        // Height decides on a short, wide screen.
        assert_eq!(ui.starting_window_size(Some((5120, 1400))), (1400, 840));
        let wide = UiConfig {
            width: 1920,
            height: 720,
            ..UiConfig::default()
        };
        assert_eq!(wide.starting_window_size(Some((3840, 2160))), (1920, 720));
    }

    #[test]
    fn config_validation() {
        assert!(UiConfig::default().validate().is_ok());
        let zero = UiConfig {
            width: 0,
            ..UiConfig::default()
        };
        assert!(zero.validate().is_err());
        let huge = UiConfig {
            width: MAX_DIMENSION + 1,
            ..UiConfig::default()
        };
        assert!(huge.validate().is_err());
    }
}
