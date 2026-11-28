//! HID devices the receiver exposes to the iPhone, and their input reports.
//!
//! The iPhone learns each device from `/info` (`hidDevices`: uuid, name, descriptor, …) and
//! receives reports through `hidSendReport` commands on the event channel. Reports carry no
//! report-ID byte because none of these descriptors declare one.

/// HID device identifiers used in `/info` and `hidSendReport`.
pub mod uuid {
    /// Touchscreen.
    pub const TOUCHSCREEN: &str = "6F3E2C1A-0B7D-4F59-9C1E-2A6B8D4F0E01";
    /// Rotary knob with select/home/back.
    pub const KNOB: &str = "6F3E2C1A-0B7D-4F59-9C1E-2A6B8D4F0E02";
    /// Media playback buttons.
    pub const MEDIA_BUTTONS: &str = "6F3E2C1A-0B7D-4F59-9C1E-2A6B8D4F0E03";
}

/// USB vendor ID reported for our HID devices (none assigned; zero is accepted).
pub const VENDOR_ID: u32 = 0;
/// USB product ID reported for our HID devices.
pub const PRODUCT_ID: u32 = 0;

/// Number of simultaneous touches the touchscreen reports.
pub const MAX_FINGERS: usize = 2;
/// Length of a touchscreen report.
pub const TOUCH_REPORT_LEN: usize = 6 * MAX_FINGERS;

/// Report descriptor of a two-finger touchscreen whose coordinates are display pixels.
///
/// Each finger is `[contact index u8][tip switch bit + 7 padding bits][X u16 LE][Y u16 LE]`,
/// with X in `0..=width-1` and Y in `0..=height-1`.
pub fn touchscreen_descriptor(width: u16, height: u16) -> Vec<u8> {
    let [x_lo, x_hi] = width.saturating_sub(1).min(0x7FFF).to_le_bytes();
    let [y_lo, y_hi] = height.saturating_sub(1).min(0x7FFF).to_le_bytes();
    let mut d = vec![
        0x05, 0x0D, // Usage Page (Digitizers)
        0x09, 0x04, // Usage (Touch Screen)
        0xA1, 0x01, // Collection (Application)
    ];
    for _ in 0..MAX_FINGERS {
        d.extend_from_slice(&[
            0x09, 0x22, //   Usage (Finger)
            0xA1, 0x02, //   Collection (Logical)
            0x09, 0x38, //     Usage (Transducer Index)
            0x15, 0x00, //     Logical Minimum (0)
            0x25, 0x01, //     Logical Maximum (1)
            0x75, 0x08, //     Report Size (8)
            0x95, 0x01, //     Report Count (1)
            0x81, 0x02, //     Input (Data, Variable, Absolute)
            0x09, 0x42, //     Usage (Tip Switch)
            0x15, 0x00, //     Logical Minimum (0)
            0x25, 0x01, //     Logical Maximum (1)
            0x75, 0x01, //     Report Size (1)
            0x95, 0x01, //     Report Count (1)
            0x81, 0x02, //     Input (Data, Variable, Absolute)
            0x75, 0x07, //     Report Size (7)
            0x95, 0x01, //     Report Count (1)
            0x81, 0x03, //     Input (Constant) padding
            0x05, 0x01, //     Usage Page (Generic Desktop)
            0x09, 0x30, //     Usage (X)
            0x15, 0x00, //     Logical Minimum (0)
            0x26, x_lo, x_hi, // Logical Maximum (width - 1)
            0x75, 0x10, //     Report Size (16)
            0x95, 0x01, //     Report Count (1)
            0x81, 0x02, //     Input (Data, Variable, Absolute)
            0x09, 0x31, //     Usage (Y)
            0x15, 0x00, //     Logical Minimum (0)
            0x26, y_lo, y_hi, // Logical Maximum (height - 1)
            0x81, 0x02, //     Input (Data, Variable, Absolute)
            0x05, 0x0D, //     Usage Page (Digitizers)
            0xC0, //   End Collection
        ]);
    }
    d.push(0xC0); // End Collection
    d
}

/// One finger's state.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Touch {
    /// Whether the finger is touching the screen.
    pub down: bool,
    /// X in display pixels.
    pub x: u16,
    /// Y in display pixels.
    pub y: u16,
}

/// Builds a touchscreen report from the state of each finger slot.
pub fn touchscreen_report(fingers: &[Touch; MAX_FINGERS]) -> [u8; TOUCH_REPORT_LEN] {
    let mut report = [0u8; TOUCH_REPORT_LEN];
    let (chunks, _) = report.as_chunks_mut::<6>();
    for (slot, (touch, chunk)) in fingers.iter().zip(chunks.iter_mut()).enumerate() {
        chunk[0] = u8::try_from(slot).unwrap_or(u8::MAX);
        chunk[1] = u8::from(touch.down);
        chunk[2..4].copy_from_slice(&touch.x.to_le_bytes());
        chunk[4..6].copy_from_slice(&touch.y.to_le_bytes());
    }
    report
}

/// Report descriptor of a knob: select/home/back buttons, X/Y nudges, and a rotary wheel.
///
/// Report: `[buttons: select 0x01, home 0x02, back 0x04][X i8][Y i8][wheel i8 relative]`.
pub fn knob_descriptor() -> Vec<u8> {
    vec![
        0x05, 0x01, // Usage Page (Generic Desktop)
        0x09, 0x08, // Usage (Multi-axis Controller)
        0xA1, 0x01, // Collection (Application)
        0x05, 0x09, //   Usage Page (Button)
        0x09, 0x01, //   Usage (Button 1)
        0x15, 0x00, //   Logical Minimum (0)
        0x25, 0x01, //   Logical Maximum (1)
        0x75, 0x01, //   Report Size (1)
        0x95, 0x01, //   Report Count (1)
        0x81, 0x02, //   Input (Data, Variable, Absolute)
        0x05, 0x0C, //   Usage Page (Consumer)
        0x0A, 0x23, 0x02, // Usage (AC Home)
        0x0A, 0x24, 0x02, // Usage (AC Back)
        0x95, 0x02, //   Report Count (2)
        0x81, 0x02, //   Input (Data, Variable, Absolute)
        0x75, 0x05, //   Report Size (5)
        0x95, 0x01, //   Report Count (1)
        0x81, 0x03, //   Input (Constant) padding
        0x05, 0x01, //   Usage Page (Generic Desktop)
        0x09, 0x30, //   Usage (X)
        0x09, 0x31, //   Usage (Y)
        0x15, 0x81, //   Logical Minimum (-127)
        0x25, 0x7F, //   Logical Maximum (127)
        0x75, 0x08, //   Report Size (8)
        0x95, 0x02, //   Report Count (2)
        0x81, 0x02, //   Input (Data, Variable, Absolute)
        0x09, 0x38, //   Usage (Wheel)
        0x95, 0x01, //   Report Count (1)
        0x81, 0x06, //   Input (Data, Variable, Relative)
        0xC0, // End Collection
    ]
}

/// Knob input.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct KnobState {
    /// Select (press) button.
    pub select: bool,
    /// Home button.
    pub home: bool,
    /// Back button.
    pub back: bool,
    /// Horizontal nudge, -127..=127.
    pub x: i8,
    /// Vertical nudge, -127..=127.
    pub y: i8,
    /// Rotation steps since the last report (positive = clockwise).
    pub wheel: i8,
}

/// Builds a knob report.
pub fn knob_report(state: KnobState) -> [u8; 4] {
    let buttons =
        u8::from(state.select) | (u8::from(state.home) << 1) | (u8::from(state.back) << 2);
    [
        buttons,
        state.x.to_le_bytes()[0],
        state.y.to_le_bytes()[0],
        state.wheel.to_le_bytes()[0],
    ]
}

/// Media buttons, in descriptor order (the report value is the index).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum MediaButton {
    /// Play.
    Play = 1,
    /// Pause.
    Pause = 2,
    /// Toggle play/pause.
    PlayPause = 3,
    /// Next track.
    Next = 4,
    /// Previous track.
    Previous = 5,
}

/// Report descriptor of the media buttons: a one-byte array index, 0 meaning released.
pub fn media_buttons_descriptor() -> Vec<u8> {
    vec![
        0x05, 0x0C, // Usage Page (Consumer)
        0x09, 0x01, // Usage (Consumer Control)
        0xA1, 0x01, // Collection (Application)
        0x15, 0x00, //   Logical Minimum (0)
        0x25, 0x05, //   Logical Maximum (5)
        0x75, 0x08, //   Report Size (8)
        0x95, 0x01, //   Report Count (1)
        0x09, 0x00, //   Usage (Unassigned): index 0 = released
        0x09, 0xB0, //   Usage (Play)
        0x09, 0xB1, //   Usage (Pause)
        0x09, 0xCD, //   Usage (Play/Pause)
        0x09, 0xB5, //   Usage (Scan Next Track)
        0x09, 0xB6, //   Usage (Scan Previous Track)
        0x81, 0x00, //   Input (Data, Array, Absolute)
        0xC0, // End Collection
    ]
}

/// Builds a media-button report; `None` releases.
pub fn media_buttons_report(button: Option<MediaButton>) -> [u8; 1] {
    [button.map_or(0, |b| b as u8)]
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Walks a report descriptor; returns the total input report size in bits and whether
    /// every Collection is closed by an End Collection.
    fn walk(descriptor: &[u8]) -> (usize, bool) {
        let (mut size, mut count, mut total, mut depth, mut i) = (0usize, 0usize, 0usize, 0i32, 0);
        while i < descriptor.len() {
            let prefix = descriptor[i];
            let len = match prefix & 0x03 {
                3 => 4,
                n => usize::from(n),
            };
            let value = descriptor[i + 1..i + 1 + len]
                .iter()
                .rev()
                .fold(0usize, |acc, &b| (acc << 8) | usize::from(b));
            match prefix & 0xFC {
                0x74 => size = value,
                0x94 => count = value,
                0x80 => total += size * count,
                0xA0 => depth += 1,
                0xC0 => depth -= 1,
                _ => {}
            }
            i += 1 + len;
        }
        (total, depth == 0)
    }

    fn input_bits(descriptor: &[u8]) -> usize {
        walk(descriptor).0
    }

    fn balanced(descriptor: &[u8]) -> bool {
        walk(descriptor).1
    }

    #[test]
    fn touchscreen_descriptor_matches_report_layout() {
        let descriptor = touchscreen_descriptor(1280, 720);
        assert_eq!(input_bits(&descriptor), TOUCH_REPORT_LEN * 8);
        assert!(balanced(&descriptor));
        // Logical maximum of X is width - 1, little-endian.
        assert!(descriptor.windows(3).any(|w| w == [0x26, 0xFF, 0x04]));
        assert!(descriptor.windows(3).any(|w| w == [0x26, 0xCF, 0x02]));
    }

    #[test]
    fn touchscreen_report_layout() {
        let report = touchscreen_report(&[
            Touch {
                down: true,
                x: 0x0123,
                y: 0x0456,
            },
            Touch::default(),
        ]);
        assert_eq!(report, [0, 1, 0x23, 0x01, 0x56, 0x04, 1, 0, 0, 0, 0, 0]);
    }

    #[test]
    fn knob_descriptor_matches_report_layout() {
        let descriptor = knob_descriptor();
        assert_eq!(input_bits(&descriptor), 32);
        assert!(balanced(&descriptor));
        assert_eq!(
            knob_report(KnobState {
                select: true,
                back: true,
                wheel: -1,
                ..KnobState::default()
            }),
            [0x05, 0, 0, 0xFF]
        );
    }

    #[test]
    fn media_descriptor_matches_report_layout() {
        let descriptor = media_buttons_descriptor();
        assert_eq!(input_bits(&descriptor), 8);
        assert!(balanced(&descriptor));
        assert_eq!(media_buttons_report(Some(MediaButton::Next)), [4]);
        assert_eq!(media_buttons_report(None), [0]);
    }
}
