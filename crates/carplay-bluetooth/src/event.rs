//! Events reported while the Bluetooth service runs.

use std::fmt;

use crate::format_address;

/// Something that happened on the adapter, for logging or a UI.
///
/// Delivered through the broadcast channel returned by `Bluetooth::events`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum BluetoothEvent {
    /// A device finished pairing (BlueZ `Device1.Paired` became true).
    Paired {
        /// Device address, most significant byte first.
        peer: [u8; 6],
    },
    /// A device connected at the baseband level (`Device1.Connected` became true).
    Connected {
        /// Device address, most significant byte first.
        peer: [u8; 6],
    },
    /// A device disconnected (`Device1.Connected` became false).
    Disconnected {
        /// Device address, most significant byte first.
        peer: [u8; 6],
    },
    /// Numeric comparison during pairing. The agent has already confirmed it; a UI should
    /// show the six-digit `passkey` so the user can check it matches the phone.
    PasskeyConfirmation {
        /// Device address, most significant byte first.
        peer: [u8; 6],
        /// The value to show, 0..=999999. Display it zero-padded to six digits.
        passkey: u32,
    },
    /// Passkey entry during pairing: the remote device has a keyboard and the user must type
    /// `passkey` on it. Not used by iPhones, which do numeric comparison.
    PasskeyDisplay {
        /// Device address, most significant byte first.
        peer: [u8; 6],
        /// The value to show, 0..=999999. Display it zero-padded to six digits.
        passkey: u32,
    },
}

impl BluetoothEvent {
    /// Address of the device the event is about.
    pub fn peer(&self) -> [u8; 6] {
        match *self {
            Self::Paired { peer }
            | Self::Connected { peer }
            | Self::Disconnected { peer }
            | Self::PasskeyConfirmation { peer, .. }
            | Self::PasskeyDisplay { peer, .. } => peer,
        }
    }
}

impl fmt::Display for BluetoothEvent {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let peer = format_address(self.peer());
        match self {
            Self::Paired { .. } => write!(f, "{peer} paired"),
            Self::Connected { .. } => write!(f, "{peer} connected"),
            Self::Disconnected { .. } => write!(f, "{peer} disconnected"),
            Self::PasskeyConfirmation { passkey, .. } => {
                write!(f, "{peer} pairing: confirm passkey {passkey:06}")
            }
            Self::PasskeyDisplay { passkey, .. } => {
                write!(
                    f,
                    "{peer} pairing: enter passkey {passkey:06} on the device"
                )
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const PEER: [u8; 6] = [0x0a, 0x1b, 0x2c, 0x3d, 0x4e, 0x5f];

    #[test]
    fn display_pads_passkey() {
        let ev = BluetoothEvent::PasskeyConfirmation {
            peer: PEER,
            passkey: 42,
        };
        assert_eq!(
            ev.to_string(),
            "0A:1B:2C:3D:4E:5F pairing: confirm passkey 000042"
        );
        assert_eq!(ev.peer(), PEER);
    }

    #[test]
    fn display_connection_events() {
        assert_eq!(
            BluetoothEvent::Disconnected { peer: PEER }.to_string(),
            "0A:1B:2C:3D:4E:5F disconnected"
        );
    }
}
