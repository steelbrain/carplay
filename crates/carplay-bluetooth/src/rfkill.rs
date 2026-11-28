//! rfkill state of a Bluetooth adapter, read from sysfs (`/sys/class/rfkill`).
//!
//! BlueZ reports a blocked adapter only as a generic "Failed" error when powering on, so the
//! crate reads the switch state itself to produce an actionable error.

use std::fs;
use std::path::Path;

/// Where the kernel exposes rfkill switches.
pub(crate) const SYSFS_RFKILL: &str = "/sys/class/rfkill";

/// Combined rfkill state of the switches that affect one Bluetooth adapter.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct RfkillState {
    /// Blocked in software (`rfkill block`); `rfkill unblock bluetooth` clears it.
    pub(crate) soft: bool,
    /// Blocked by a hardware switch or firmware setting; software cannot clear it.
    pub(crate) hard: bool,
}

impl RfkillState {
    pub(crate) fn is_blocked(self) -> bool {
        self.soft || self.hard
    }
}

/// Reads the rfkill switches under `root` that affect `adapter` (for example `hci0`).
///
/// A switch counts if its type is `bluetooth` and it is either the adapter's own switch
/// (named after the adapter) or a platform-wide switch (any name not of the form `hciN`,
/// such as a laptop's `tpacpi_bluetooth_sw`). Returns `None` if no such switch exists or
/// sysfs is unreadable.
pub(crate) fn adapter_state(root: &Path, adapter: &str) -> Option<RfkillState> {
    let mut found = None::<RfkillState>;
    for entry in fs::read_dir(root).ok()?.flatten() {
        let dir = entry.path();
        let read = |file: &str| fs::read_to_string(dir.join(file)).ok();
        if read("type").as_deref().map(str::trim) != Some("bluetooth") {
            continue;
        }
        let Some(name) = read("name") else { continue };
        let name = name.trim();
        if name != adapter && is_hci_name(name) {
            continue;
        }
        let flag = |file: &str| read(file).is_some_and(|v| v.trim() == "1");
        let state = found.get_or_insert_with(RfkillState::default);
        state.soft |= flag("soft");
        state.hard |= flag("hard");
    }
    found
}

fn is_hci_name(name: &str) -> bool {
    name.strip_prefix("hci")
        .is_some_and(|n| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicU32, Ordering};

    struct FakeSysfs(PathBuf);

    impl FakeSysfs {
        fn new() -> Self {
            static N: AtomicU32 = AtomicU32::new(0);
            let dir = std::env::temp_dir().join(format!(
                "carplay-bt-rfkill-{}-{}",
                std::process::id(),
                N.fetch_add(1, Ordering::Relaxed)
            ));
            fs::create_dir_all(&dir).unwrap();
            Self(dir)
        }

        fn switch(&self, idx: u32, kind: &str, name: &str, soft: u8, hard: u8) -> &Self {
            let dir = self.0.join(format!("rfkill{idx}"));
            fs::create_dir_all(&dir).unwrap();
            fs::write(dir.join("type"), format!("{kind}\n")).unwrap();
            fs::write(dir.join("name"), format!("{name}\n")).unwrap();
            fs::write(dir.join("soft"), format!("{soft}\n")).unwrap();
            fs::write(dir.join("hard"), format!("{hard}\n")).unwrap();
            self
        }
    }

    impl Drop for FakeSysfs {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn unblocked_adapter() {
        let sys = FakeSysfs::new();
        sys.switch(0, "bluetooth", "hci0", 0, 0)
            .switch(1, "wlan", "phy0", 1, 0);
        let state = adapter_state(&sys.0, "hci0").unwrap();
        assert!(!state.is_blocked());
    }

    #[test]
    fn soft_blocked_adapter() {
        let sys = FakeSysfs::new();
        sys.switch(0, "bluetooth", "hci0", 1, 0);
        assert_eq!(
            adapter_state(&sys.0, "hci0"),
            Some(RfkillState {
                soft: true,
                hard: false
            })
        );
    }

    #[test]
    fn other_adapter_is_ignored_but_platform_switch_counts() {
        let sys = FakeSysfs::new();
        sys.switch(0, "bluetooth", "hci0", 0, 0)
            .switch(1, "bluetooth", "hci1", 1, 1)
            .switch(2, "bluetooth", "tpacpi_bluetooth_sw", 0, 1);
        assert_eq!(
            adapter_state(&sys.0, "hci0"),
            Some(RfkillState {
                soft: false,
                hard: true
            })
        );
    }

    #[test]
    fn missing_sysfs() {
        assert_eq!(
            adapter_state(Path::new("/nonexistent/rfkill"), "hci0"),
            None
        );
        let sys = FakeSysfs::new();
        sys.switch(0, "wlan", "phy0", 1, 1);
        assert_eq!(adapter_state(&sys.0, "hci0"), None);
    }

    #[test]
    fn hci_names() {
        assert!(is_hci_name("hci0"));
        assert!(is_hci_name("hci12"));
        assert!(!is_hci_name("hci"));
        assert!(!is_hci_name("hcix"));
        assert!(!is_hci_name("tpacpi_bluetooth_sw"));
    }
}
