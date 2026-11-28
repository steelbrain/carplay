//! Paired phones known to BlueZ.

/// Bluetooth SIG company identifier of Apple, as reported in a Device ID record.
const APPLE_BLUETOOTH_VENDOR: u32 = 0x004c;

/// USB vendor ID of Apple, for Device ID records with a USB vendor source.
const APPLE_USB_VENDOR: u32 = 0x05ac;

/// A paired device that can be dialed with `Bluetooth::connect_iap2`.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub struct PairedDevice {
    /// Device address, most significant byte first.
    pub address: [u8; 6],
    /// Display name (BlueZ `Device1.Alias`: the user-set alias, else the device's name,
    /// else its address).
    pub name: String,
    /// Whether the device is connected at the baseband level right now.
    pub connected: bool,
    /// Whether the device's SDP records list the iPhone iAP2 service
    /// ([`IAP2_DEVICE_UUID`](crate::IAP2_DEVICE_UUID)). Without it `connect_iap2` fails.
    pub iap2: bool,
}

impl PairedDevice {
    /// Creates a value; mainly for tests of code that consumes the list.
    pub fn new(address: [u8; 6], name: String, connected: bool, iap2: bool) -> Self {
        Self {
            address,
            name,
            connected,
            iap2,
        }
    }
}

/// Whether a Device ID (modalias) names Apple as the vendor.
///
/// `source` is BlueZ's modalias source: `bluetooth` (vendor is a Bluetooth SIG company
/// ID) or `usb` (vendor is a USB vendor ID).
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
pub(crate) fn is_apple_vendor(source: &str, vendor: u32) -> bool {
    match source {
        "bluetooth" => vendor == APPLE_BLUETOOTH_VENDOR,
        "usb" => vendor == APPLE_USB_VENDOR,
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn apple_vendor_ids() {
        assert!(is_apple_vendor("bluetooth", 0x004c));
        assert!(is_apple_vendor("usb", 0x05ac));
        assert!(!is_apple_vendor("bluetooth", 0x05ac));
        assert!(!is_apple_vendor("usb", 0x004c));
        assert!(!is_apple_vendor("bluetooth", 0x0046));
        assert!(!is_apple_vendor("unknown", 0x004c));
    }
}
