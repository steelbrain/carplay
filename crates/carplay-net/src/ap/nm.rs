//! NetworkManager hand-off: an interface the AP takes over is marked unmanaged through
//! `nmcli` while the AP runs and handed back afterwards; a virtual interface the AP creates
//! gets a runtime udev rule first, so NetworkManager never manages it. NetworkManager itself
//! is never restarted, and every change is runtime-only (`nmcli device set` does not touch
//! configuration files; the udev rule lives under `/run`).

use std::path::{Path, PathBuf};

use tokio::process::Command;

use super::udev;
use crate::{Error, Result};

/// nmcli exit code when NetworkManager is not running.
const NMCLI_NOT_RUNNING: i32 = 8;
/// nmcli exit code when the device does not exist (for NetworkManager).
const NMCLI_NOT_FOUND: i32 = 10;

/// If NetworkManager manages `interface`, marks it unmanaged and returns `true`: from then
/// on the interface must be handed back, even if [`wait_released`] fails. Returns `false`
/// when there is nothing to undo (no nmcli, NetworkManager not running, device unknown to
/// it, or already unmanaged).
pub(crate) async fn release(interface: &str) -> Result<bool> {
    let Some(state) = device_state(interface).await else {
        return Ok(false);
    };
    if is_unmanaged(&state) {
        tracing::debug!(%interface, "NetworkManager does not manage the interface");
        return Ok(false);
    }
    tracing::info!(%interface, %state, "marking interface unmanaged in NetworkManager for the AP's lifetime");
    run(&["device", "set", interface, "managed", "no"]).await?;
    Ok(true)
}

/// Waits up to 5 s for NetworkManager to show `interface` unmanaged after [`release`].
pub(crate) async fn wait_released(interface: &str) -> Result<()> {
    for _ in 0..50 {
        if device_state(interface)
            .await
            .is_none_or(|s| is_unmanaged(&s))
        {
            return Ok(());
        }
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    }
    Err(Error::Timeout(format!(
        "NetworkManager did not release `{interface}` within 5 s"
    )))
}

/// A runtime udev rule (under `/run`, so it never outlives a reboot) that tells
/// NetworkManager to leave an interface alone. Written before the interface exists, so
/// NetworkManager sees `NM_UNMANAGED=1` the moment the device appears: without it,
/// NetworkManager picks up a new Wi-Fi interface and attaches its wpa_supplicant while the
/// AP program starts on it, which makes the start fail.
#[derive(Debug)]
pub(crate) struct UnmanagedRule {
    path: PathBuf,
}

impl UnmanagedRule {
    /// Writes the rule for interface `name`, if udev runs (`/run/udev` exists); `None`
    /// otherwise, when the permanent rule ([`udev::PERSISTENT_RULE_PATH`]) already covers
    /// `name`, or when this process may not write there (not root): NetworkManager is
    /// then released through `nmcli` once the interface exists.
    pub(crate) fn install(name: &str) -> Result<Option<Self>> {
        if udev::persistent_rule_covers(Path::new(udev::PERSISTENT_RULE_PATH), name) {
            tracing::debug!(
                interface = name,
                "the permanent udev rule keeps NetworkManager off the interface"
            );
            return Ok(None);
        }
        let dir = Path::new("/run/udev");
        if !dir.is_dir() {
            return Ok(None);
        }
        let rules = dir.join("rules.d");
        let path = rules.join(format!("90-carplay-net-{name}.rules"));
        let written = std::fs::create_dir_all(&rules)
            .and_then(|()| std::fs::write(&path, unmanaged_rule(name)));
        match written {
            Ok(()) => {}
            Err(e) if e.kind() == std::io::ErrorKind::PermissionDenied => {
                tracing::warn!(
                    interface = name,
                    "cannot write {} without root, and {} is not installed; NetworkManager may \
                     try to manage the interface",
                    path.display(),
                    udev::PERSISTENT_RULE_PATH
                );
                return Ok(None);
            }
            Err(e) => return Err(Error::io(format!("writing {}", path.display()), e)),
        }
        reload_udev();
        Ok(Some(Self { path }))
    }

    /// Removes the rule. Blocking; used from cleanup paths.
    pub(crate) fn remove(self) -> std::result::Result<(), String> {
        let result = std::fs::remove_file(&self.path)
            .map_err(|e| format!("removing {}: {e}", self.path.display()));
        reload_udev();
        result
    }
}

fn unmanaged_rule(name: &str) -> String {
    format!(
        "# Written by carplay-net while it runs an access point on {name}; removed on exit.\n\
         ACTION==\"add|change\", SUBSYSTEM==\"net\", KERNEL==\"{name}\", ENV{{NM_UNMANAGED}}=\"1\"\n"
    )
}

/// Makes udev read changed rules now rather than on its next check. Failure only means
/// udev picks the change up a little later, so it is logged and ignored.
fn reload_udev() {
    match std::process::Command::new("udevadm")
        .args(["control", "--reload"])
        .output()
    {
        Ok(o) if o.status.success() => {}
        Ok(o) => tracing::debug!(status = %o.status, "udevadm control --reload failed"),
        Err(e) => tracing::debug!(error = %e, "could not run udevadm"),
    }
}

/// For an interface this process just created: if NetworkManager picked it up anyway (no
/// udev, or a NetworkManager that ignores `NM_UNMANAGED`), marks it unmanaged. Nothing
/// needs handing back afterwards, since the interface is deleted.
pub(crate) async fn release_new(interface: &str) -> Result<()> {
    if !is_running().await {
        return Ok(());
    }
    // NetworkManager shows a device it has just noticed as unmanaged until it has looked at
    // it, so give it a moment before trusting that state.
    tokio::time::sleep(std::time::Duration::from_millis(500)).await;
    if release(interface).await? {
        wait_released(interface).await?;
    }
    Ok(())
}

async fn is_running() -> bool {
    Command::new("nmcli")
        .args(["-t", "-f", "RUNNING", "general"])
        .output()
        .await
        .is_ok_and(|o| o.status.success() && String::from_utf8_lossy(&o.stdout).trim() == "running")
}

/// Hands `interface` back to NetworkManager. Blocking; used from cleanup paths.
pub(crate) fn restore_blocking(interface: &str) -> std::result::Result<(), String> {
    let output = std::process::Command::new("nmcli")
        .args(["device", "set", interface, "managed", "yes"])
        .output()
        .map_err(|e| format!("running nmcli: {e}"))?;
    if output.status.success() {
        tracing::info!(%interface, "handed interface back to NetworkManager");
        Ok(())
    } else {
        Err(format!(
            "`nmcli device set {interface} managed yes` failed ({}): {}",
            output.status,
            String::from_utf8_lossy(&output.stderr).trim()
        ))
    }
}

fn is_unmanaged(state: &str) -> bool {
    state.starts_with("10 ") || state.contains("unmanaged")
}

/// `GENERAL.STATE`, for example `100 (connected)` or `10 (unmanaged)`.
async fn device_state(interface: &str) -> Option<String> {
    let output = Command::new("nmcli")
        .args(["-t", "-g", "GENERAL.STATE", "device", "show", interface])
        .output()
        .await;
    let output = match output {
        Ok(o) => o,
        Err(e) => {
            if e.kind() != std::io::ErrorKind::NotFound {
                tracing::warn!(error = %e, "could not run nmcli; assuming NetworkManager is absent");
            }
            return None;
        }
    };
    if !output.status.success() {
        if !matches!(
            output.status.code(),
            Some(NMCLI_NOT_RUNNING | NMCLI_NOT_FOUND)
        ) {
            tracing::warn!(
                status = %output.status,
                stderr = %String::from_utf8_lossy(&output.stderr).trim(),
                "nmcli device show failed; assuming NetworkManager does not manage the interface"
            );
        }
        return None;
    }
    Some(String::from_utf8_lossy(&output.stdout).trim().to_owned())
}

async fn run(args: &[&str]) -> Result<()> {
    let command = format!("nmcli {}", args.join(" "));
    let output = Command::new("nmcli")
        .args(args)
        .output()
        .await
        .map_err(|e| Error::Command {
            command: command.clone(),
            detail: e.to_string(),
        })?;
    if output.status.success() {
        Ok(())
    } else {
        Err(Error::Command {
            command,
            detail: format!(
                "{}: {}",
                output.status,
                String::from_utf8_lossy(&output.stderr).trim()
            ),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unmanaged_rule_matches_only_the_interface() {
        assert_eq!(
            unmanaged_rule("carplay0"),
            "# Written by carplay-net while it runs an access point on carplay0; removed on exit.\n\
             ACTION==\"add|change\", SUBSYSTEM==\"net\", KERNEL==\"carplay0\", ENV{NM_UNMANAGED}=\"1\"\n"
        );
    }

    #[test]
    fn recognizes_states() {
        assert!(is_unmanaged("10 (unmanaged)"));
        assert!(!is_unmanaged("100 (connected)"));
        assert!(!is_unmanaged("30 (disconnected)"));
    }
}
