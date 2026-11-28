//! Bluetooth Class of Device (CoD) arithmetic.
//!
//! A CoD is 24 bits: service class bits 23..13, major device class bits 12..8, minor
//! device class bits 7..2, and a 2-bit format type (always `00`) in bits 1..0.

use std::fmt;

/// Major device class "Audio/Video".
pub const MAJOR_AUDIO_VIDEO: u8 = 0x04;

/// Minor device class "Car audio" within the Audio/Video major class.
pub const MINOR_CAR_AUDIO: u8 = 0x08;

/// A 24-bit Bluetooth Class of Device value, as BlueZ reports it in `Adapter1.Class`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct ClassOfDevice(u32);

impl ClassOfDevice {
    /// Major "Audio/Video", minor "Car audio", no service bits.
    ///
    /// The kernel fills in the service class bits from the registered service UUIDs, so only
    /// the major and minor parts are settable.
    pub const CAR_AUDIO: Self = Self::from_parts(MAJOR_AUDIO_VIDEO, MINOR_CAR_AUDIO);

    /// Wraps a raw value, discarding anything above bit 23.
    pub const fn from_raw(raw: u32) -> Self {
        Self(raw & 0x00ff_ffff)
    }

    /// Builds a class from a major (5 bits) and minor (6 bits) device class.
    pub const fn from_parts(major: u8, minor: u8) -> Self {
        Self((((major & 0x1f) as u32) << 8) | (((minor & 0x3f) as u32) << 2))
    }

    /// The raw 24-bit value.
    pub const fn raw(self) -> u32 {
        self.0
    }

    /// Major device class (bits 12..8).
    pub const fn major(self) -> u8 {
        ((self.0 >> 8) & 0x1f) as u8
    }

    /// Minor device class (bits 7..2), not shifted.
    pub const fn minor(self) -> u8 {
        ((self.0 >> 2) & 0x3f) as u8
    }

    /// Whether the major and minor parts say "Car audio".
    pub const fn is_car_audio(self) -> bool {
        self.major() == MAJOR_AUDIO_VIDEO && self.minor() == MINOR_CAR_AUDIO
    }

    /// Parameters of the kernel mgmt "Set Device Class" command (opcode `0x000E`).
    ///
    /// The kernel stores the two bytes directly as CoD octets 1 and 0, so the minor byte is
    /// the minor class shifted left by 2 (format bits zero). BlueZ's own `set_dev_class`
    /// does the same shift.
    pub const fn mgmt_params(self) -> (u8, u8) {
        (self.major(), self.minor() << 2)
    }
}

impl fmt::Display for ClassOfDevice {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "0x{:06x} (major 0x{:02x}, minor 0x{:02x})",
            self.raw(),
            self.major(),
            self.minor()
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn car_audio_value() {
        assert_eq!(ClassOfDevice::CAR_AUDIO.raw(), 0x00_0420);
        assert!(ClassOfDevice::CAR_AUDIO.is_car_audio());
        assert_eq!(ClassOfDevice::CAR_AUDIO.mgmt_params(), (0x04, 0x20));
    }

    #[test]
    fn decodes_common_classes() {
        // Car audio with Audio + Rendering service bits, as many head units report it.
        let car = ClassOfDevice::from_raw(0x24_0420);
        assert!(car.is_car_audio());
        assert_eq!(
            car.mgmt_params(),
            (0x04, 0x20),
            "service bits are not settable"
        );
        // A desktop computer with several service bits (what a stock BlueZ host reports).
        let desktop = ClassOfDevice::from_raw(0x7c_0104);
        assert_eq!(desktop.major(), 0x01);
        assert_eq!(desktop.minor(), 0x01);
        assert!(!desktop.is_car_audio());
        assert_eq!(desktop.mgmt_params(), (0x01, 0x04));
    }

    #[test]
    fn from_raw_masks_to_24_bits() {
        assert_eq!(ClassOfDevice::from_raw(0xff24_0420).raw(), 0x24_0420);
    }

    #[test]
    fn round_trips_parts() {
        for major in 0..=0x1f {
            for minor in 0..=0x3f {
                let cod = ClassOfDevice::from_parts(major, minor);
                assert_eq!((cod.major(), cod.minor()), (major, minor));
                assert_eq!(cod.raw() & 0b11, 0, "format bits must stay zero");
            }
        }
    }

    #[test]
    fn display() {
        assert_eq!(
            ClassOfDevice::from_raw(0x24_0420).to_string(),
            "0x240420 (major 0x04, minor 0x08)"
        );
    }
}
