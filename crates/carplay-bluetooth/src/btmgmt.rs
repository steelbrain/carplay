//! Setting the Class of Device with BlueZ's `btmgmt` tool.
//!
//! BlueZ has no D-Bus method for the Class of Device (`Adapter1.Class` is read-only). The
//! kernel's mgmt interface has one (Set Device Class, opcode `0x000E`), but reaching it
//! needs an `AF_BLUETOOTH` socket bound to the HCI control channel, and no safe Rust API
//! can bind that address family. This workspace keeps `unsafe` out of everything but the
//! media FFI, so the crate runs `btmgmt` (shipped with BlueZ, in `bluez-utils` on Arch)
//! instead and checks the result through `Adapter1.Class`.

use std::time::Duration;

use crate::class::ClassOfDevice;

/// Upper bound for one `btmgmt` run. The controller holds the class change while it pages
/// a device (up to 5.12 s by default, more if a page is queued behind it), which happens
/// whenever the receiver dials a phone that is out of range.
const TIMEOUT: Duration = Duration::from_secs(12);

/// How often to retry while the kernel reports Busy, and how long to wait in between.
const BUSY_RETRIES: u32 = 20;
const BUSY_DELAY: Duration = Duration::from_millis(100);

/// Result of one `btmgmt class` run.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Outcome {
    /// The kernel accepted the new class.
    Set,
    /// `btmgmt` is not installed.
    NotInstalled,
    /// The kernel refused: the process lacks `CAP_NET_ADMIN`.
    NotPermitted,
    /// The kernel is still applying another class or EIR change (mgmt status `0x0a`),
    /// typically the UUID updates bluetoothd sends when a profile is (un)registered.
    Busy,
    /// Anything else, with `btmgmt`'s output (ANSI colors removed).
    Failed(String),
}

/// Arguments for `btmgmt` that set the major and minor class of controller `index`.
pub(crate) fn class_args(index: u16, class: ClassOfDevice) -> [String; 5] {
    let (major, minor) = class.mgmt_params();
    [
        "--index".to_owned(),
        index.to_string(),
        "class".to_owned(),
        major.to_string(),
        minor.to_string(),
    ]
}

/// Interprets the exit status and combined output of `btmgmt class`.
pub(crate) fn classify(success: bool, output: &str) -> Outcome {
    let text = strip_ansi(output);
    if success {
        Outcome::Set
    } else if text.contains("Permission Denied") || text.contains("status 0x14") {
        Outcome::NotPermitted
    } else if text.contains("status 0x0a") {
        Outcome::Busy
    } else {
        Outcome::Failed(text.trim().to_owned())
    }
}

/// Runs `btmgmt` to set the class of controller `index`, retrying for up to two seconds
/// while the kernel reports Busy.
pub(crate) async fn set_class(index: u16, class: ClassOfDevice) -> Outcome {
    let mut outcome = set_class_once(index, class).await;
    for _ in 0..BUSY_RETRIES {
        if outcome != Outcome::Busy {
            break;
        }
        tokio::time::sleep(BUSY_DELAY).await;
        outcome = set_class_once(index, class).await;
    }
    outcome
}

async fn set_class_once(index: u16, class: ClassOfDevice) -> Outcome {
    let mut cmd = tokio::process::Command::new("btmgmt");
    cmd.args(class_args(index, class))
        .stdin(std::process::Stdio::null())
        .kill_on_drop(true);
    match tokio::time::timeout(TIMEOUT, cmd.output()).await {
        Err(_) => Outcome::Failed(format!("btmgmt did not finish within {TIMEOUT:?}")),
        Ok(Err(e)) if e.kind() == std::io::ErrorKind::NotFound => Outcome::NotInstalled,
        Ok(Err(e)) => Outcome::Failed(format!("could not run btmgmt: {e}")),
        Ok(Ok(out)) => {
            let mut text = String::from_utf8_lossy(&out.stdout).into_owned();
            text.push_str(&String::from_utf8_lossy(&out.stderr));
            classify(out.status.success(), &text)
        }
    }
}

/// Parses the controller index out of an adapter name such as `hci0`.
pub(crate) fn controller_index(adapter: &str) -> Option<u16> {
    let digits = adapter.strip_prefix("hci")?;
    if digits.is_empty() || !digits.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    digits.parse().ok()
}

/// Removes ANSI escape sequences (`ESC [ ... final-byte`) that `btmgmt` uses for colors.
fn strip_ansi(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut chars = s.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '\u{1b}' {
            if chars.peek() == Some(&'[') {
                chars.next();
                // Parameter and intermediate bytes, then one final byte in 0x40..=0x7e.
                for c in chars.by_ref() {
                    if ('\u{40}'..='\u{7e}').contains(&c) {
                        break;
                    }
                }
            }
            continue;
        }
        out.push(c);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn args_for_car_audio() {
        assert_eq!(
            class_args(0, ClassOfDevice::CAR_AUDIO),
            ["--index", "0", "class", "4", "32"]
        );
        assert_eq!(
            class_args(2, ClassOfDevice::from_raw(0x7c_0104)),
            ["--index", "2", "class", "1", "4"]
        );
    }

    #[test]
    fn classifies_permission_denied() {
        // Captured from btmgmt 5.88 run without CAP_NET_ADMIN.
        let out = "\u{1b}[0;91mSet Dev Class failed, status 0x14 (Permission Denied)\n\u{1b}[0m";
        assert_eq!(classify(false, out), Outcome::NotPermitted);
    }

    #[test]
    fn classifies_busy() {
        // Captured from btmgmt 5.88 while bluetoothd was removing profile UUIDs.
        let out = "\u{1b}[0;91mSet Dev Class failed, status 0x0a (Busy)\n\u{1b}[0m";
        assert_eq!(classify(false, out), Outcome::Busy);
    }

    #[test]
    fn classifies_other_failures() {
        let out = "\u{1b}[0;91mSet Dev Class failed, status 0x11 (Invalid Index)\n\u{1b}[0m";
        assert_eq!(
            classify(false, out),
            Outcome::Failed("Set Dev Class failed, status 0x11 (Invalid Index)".to_owned())
        );
        assert_eq!(classify(true, "anything"), Outcome::Set);
    }

    #[test]
    fn strips_ansi() {
        assert_eq!(strip_ansi("\u{1b}[0;91mred\u{1b}[0m plain"), "red plain");
        assert_eq!(strip_ansi("no escapes"), "no escapes");
    }

    #[test]
    fn parses_controller_index() {
        assert_eq!(controller_index("hci0"), Some(0));
        assert_eq!(controller_index("hci12"), Some(12));
        assert_eq!(controller_index("hci"), None);
        assert_eq!(controller_index("hci-1"), None);
        assert_eq!(controller_index("usb0"), None);
        assert_eq!(controller_index("hci99999"), None);
    }
}
