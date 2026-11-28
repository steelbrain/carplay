//! The AP's private runtime directory (mode 0700): the config of the AP program (hostapd or
//! wpa_supplicant), PID files, and control sockets.
//!
//! The directory is named after the interface (`carplay-net-<iface>`), so it doubles as a
//! lock: a second instance on the same interface finds the first one's `owner.pid` and
//! refuses to start. A directory left behind by a crashed instance is reclaimed: the AP
//! program it started is stopped, and a virtual interface it created is deleted.

use std::fs::{self, DirBuilder, OpenOptions};
use std::io::Write as _;
use std::os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use nix::sys::signal::{Signal, kill};
use nix::unistd::{AccessFlags, Pid, access};

use crate::error::IoContext;
use crate::{Error, Result};

const OWNER_FILE: &str = "owner.pid";
const DAEMON_PID_FILE: &str = "daemon.pid";
/// Names the virtual interface this instance created, written before creating it.
const CREATED_FILE: &str = "created-interface";
/// The programs a recorded PID may belong to.
const DAEMONS: [&str; 2] = ["hostapd", "wpa_supplicant"];

/// Handle to the runtime directory. Cloning does not copy the directory.
#[derive(Debug, Clone)]
pub(crate) struct RunDir {
    path: PathBuf,
}

impl RunDir {
    /// Creates `<base>/carplay-net-<interface>`, reclaiming a stale one.
    pub(crate) fn acquire(base: Option<&Path>, interface: &str) -> Result<Self> {
        let base = base.map_or_else(default_base, Path::to_path_buf);
        let path = base.join(format!("carplay-net-{interface}"));
        if fs::symlink_metadata(&path).is_ok() {
            reclaim(&path, interface)?;
        }
        DirBuilder::new()
            .mode(0o700)
            .create(&path)
            .map_err(|e| match e.kind() {
                std::io::ErrorKind::AlreadyExists => Error::InterfaceBusy(format!(
                    "{} was created concurrently by another process",
                    path.display()
                )),
                _ => Error::io(format!("creating runtime directory {}", path.display()), e),
            })?;
        // DirBuilder's mode is filtered by the umask; make it exactly 0700.
        fs::set_permissions(&path, fs::Permissions::from_mode(0o700))
            .with_context(|| format!("setting permissions on {}", path.display()))?;
        let dir = Self { path };
        dir.write_file(OWNER_FILE, &format!("{}\n", std::process::id()))?;
        Ok(dir)
    }

    pub(crate) fn path(&self) -> &Path {
        &self.path
    }

    /// Path of a file in the directory.
    pub(crate) fn file(&self, name: &str) -> PathBuf {
        self.path.join(name)
    }

    /// Directory the AP program creates its control socket in (`ctrl_interface`).
    pub(crate) fn ctrl_dir(&self) -> PathBuf {
        self.path.join("ctrl")
    }

    /// The AP program's control socket for `interface`.
    pub(crate) fn ctrl_socket(&self, interface: &str) -> PathBuf {
        self.ctrl_dir().join(interface)
    }

    /// A path for one of our client sockets.
    pub(crate) fn client_socket(&self, name: &str) -> PathBuf {
        self.path.join(format!("{name}.sock"))
    }

    /// Records the AP program's PID so a later instance can stop it after a crash.
    pub(crate) fn write_daemon_pid(&self, pid: u32) -> Result<()> {
        self.write_file(DAEMON_PID_FILE, &format!("{pid}\n"))
    }

    /// Records that this instance is about to create virtual interface `name`, so a later
    /// instance deletes it if this one crashes.
    pub(crate) fn write_created_interface(&self, name: &str) -> Result<()> {
        self.write_file(CREATED_FILE, &format!("{name}\n"))
    }

    /// Writes a new file readable only by the owner (the config holds the passphrase).
    pub(crate) fn write_file(&self, name: &str, contents: &str) -> Result<()> {
        let path = self.path.join(name);
        let _ = fs::remove_file(&path);
        let mut file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&path)
            .with_context(|| format!("creating {}", path.display()))?;
        file.write_all(contents.as_bytes())
            .with_context(|| format!("writing {}", path.display()))
    }

    /// Removes what an AP program that has exited left: its PID file and control sockets, so
    /// the next one starts with the directory as the first did.
    pub(crate) fn clear_program_files(&self) -> std::io::Result<()> {
        for removed in [
            fs::remove_file(self.file(DAEMON_PID_FILE)),
            fs::remove_dir_all(self.ctrl_dir()),
        ] {
            match removed {
                Err(e) if e.kind() != std::io::ErrorKind::NotFound => return Err(e),
                _ => {}
            }
        }
        Ok(())
    }

    /// Deletes the directory and everything in it.
    pub(crate) fn remove(&self) -> std::io::Result<()> {
        fs::remove_dir_all(&self.path)
    }
}

fn default_base() -> PathBuf {
    let writable =
        |p: &Path| p.is_dir() && access(p, AccessFlags::W_OK | AccessFlags::X_OK).is_ok();
    let run = PathBuf::from("/run");
    if writable(&run) {
        return run;
    }
    if let Some(xdg) = std::env::var_os("XDG_RUNTIME_DIR").map(PathBuf::from)
        && writable(&xdg)
    {
        return xdg;
    }
    std::env::temp_dir()
}

fn read_pid(path: &Path) -> Option<i32> {
    fs::read_to_string(path).ok()?.trim().parse().ok()
}

/// Whether `pid` is a live (non-zombie) process, and its `comm` name.
pub(crate) fn process_state(pid: i32) -> Option<(bool, String)> {
    let stat = fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
    // Format: "pid (comm) S ..."; comm may contain spaces and parentheses.
    let open = stat.find('(')?;
    let close = stat.rfind(')')?;
    let comm = stat.get(open + 1..close)?.to_owned();
    let state = stat.get(close + 1..)?.trim_start().chars().next()?;
    Some((state != 'Z' && state != 'X', comm))
}

/// Sends SIGTERM to `pid` if it is a live process named `name`, waits up to `wait` for it
/// to exit, then sends SIGKILL. Returns whether a signal was sent.
pub(crate) fn stop_process(pid: i32, name: &str, wait: Duration) -> bool {
    match process_state(pid) {
        Some((true, comm)) if comm == name => {}
        _ => return false,
    }
    let target = Pid::from_raw(pid);
    let _ = kill(target, Signal::SIGTERM);
    let deadline = Instant::now() + wait;
    while Instant::now() < deadline {
        if !matches!(process_state(pid), Some((true, _))) {
            return true;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    tracing::warn!(
        pid,
        name,
        "process did not exit after SIGTERM; sending SIGKILL"
    );
    let _ = kill(target, Signal::SIGKILL);
    true
}

fn reclaim(path: &Path, interface: &str) -> Result<()> {
    let meta =
        fs::symlink_metadata(path).with_context(|| format!("inspecting {}", path.display()))?;
    if !meta.is_dir() {
        return Err(Error::InterfaceBusy(format!(
            "{} exists and is not a directory; remove it",
            path.display()
        )));
    }
    // Its files name a process to stop and an interface to delete, so they are acted on
    // only in a directory no one else could have written to: in the temp directory
    // fallback, any user can create one.
    if meta.uid() != nix::unistd::geteuid().as_raw() || meta.mode() & 0o022 != 0 {
        return Err(Error::InterfaceBusy(format!(
            "{} was not created by this user (or others can write to it); remove it",
            path.display()
        )));
    }
    if let Some(owner) = read_pid(&path.join(OWNER_FILE))
        && i64::from(owner) != i64::from(std::process::id())
        && matches!(process_state(owner), Some((true, _)))
    {
        return Err(Error::InterfaceBusy(format!(
            "`{interface}` is already in use by another carplay-net access point (pid {owner})"
        )));
    }
    if let Some(pid) = read_pid(&path.join(DAEMON_PID_FILE))
        && let Some(name) = DAEMONS
            .into_iter()
            .find(|name| stop_process(pid, name, Duration::from_secs(3)))
    {
        tracing::warn!(pid, %interface, "stopped {name} left behind by an earlier run");
    }
    if let Ok(name) = fs::read_to_string(path.join(CREATED_FILE)) {
        delete_leftover_interface(name.trim());
    }
    tracing::debug!(path = %path.display(), "removing stale runtime directory");
    fs::remove_dir_all(path).with_context(|| format!("removing stale {}", path.display()))
}

/// Deletes a virtual interface an earlier, crashed instance created.
fn delete_leftover_interface(name: &str) {
    if !crate::iface::exists(name) {
        return;
    }
    let deleted = crate::iface::index(name)
        .map_err(|e| e.to_string())
        .and_then(|index| {
            crate::nl80211::Nl80211::open()
                .and_then(|mut nl| nl.del_interface(index))
                .map_err(|e| e.to_string())
        });
    match deleted {
        Ok(()) => tracing::warn!(
            interface = name,
            "deleted a virtual interface left behind by an earlier run"
        ),
        Err(e) => {
            tracing::warn!(interface = name, error = %e, "could not delete a virtual interface left behind by an earlier run");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_base(tag: &str) -> PathBuf {
        let base =
            std::env::temp_dir().join(format!("carplay-net-test-{tag}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&base);
        fs::create_dir_all(&base).unwrap();
        base
    }

    #[test]
    fn creates_private_dir_and_reclaims_stale_one() {
        let base = temp_base("rundir");
        let dir = RunDir::acquire(Some(&base), "wlan9").unwrap();
        let mode = fs::metadata(dir.path()).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o700);
        dir.write_file("x.conf", "secret").unwrap();
        let file_mode = fs::metadata(dir.path().join("x.conf"))
            .unwrap()
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(file_mode, 0o600);
        assert_eq!(dir.ctrl_socket("wlan9"), dir.path().join("ctrl/wlan9"));

        // Same process: treated as stale and reclaimed.
        let again = RunDir::acquire(Some(&base), "wlan9").unwrap();
        assert!(!again.path().join("x.conf").exists());

        // A live foreign owner (pid 1) blocks acquisition.
        fs::write(again.path().join(OWNER_FILE), "1\n").unwrap();
        assert!(matches!(
            RunDir::acquire(Some(&base), "wlan9"),
            Err(Error::InterfaceBusy(_))
        ));
        fs::remove_dir_all(&base).unwrap();
    }

    #[test]
    fn leaves_a_directory_others_could_write_alone() {
        let base = temp_base("foreign");
        let stale = base.join("carplay-net-wlan9");
        fs::create_dir(&stale).unwrap();
        // A name no interface has, so reclaiming deletes nothing.
        fs::write(stale.join(CREATED_FILE), "cp-none-9\n").unwrap();
        fs::set_permissions(&stale, fs::Permissions::from_mode(0o777)).unwrap();
        assert!(matches!(
            RunDir::acquire(Some(&base), "wlan9"),
            Err(Error::InterfaceBusy(_))
        ));
        assert!(stale.join(CREATED_FILE).exists(), "not reclaimed");

        // Owned by another user (needs root to set up).
        fs::set_permissions(&stale, fs::Permissions::from_mode(0o700)).unwrap();
        if nix::unistd::geteuid().is_root() {
            nix::unistd::chown(&stale, Some(nix::unistd::Uid::from_raw(4242)), None).unwrap();
            assert!(matches!(
                RunDir::acquire(Some(&base), "wlan9"),
                Err(Error::InterfaceBusy(_))
            ));
            assert!(stale.join(CREATED_FILE).exists(), "not reclaimed");
            nix::unistd::chown(&stale, Some(nix::unistd::geteuid()), None).unwrap();
        }

        // Its own stale directory is still reclaimed.
        RunDir::acquire(Some(&base), "wlan9").unwrap();
        assert!(!stale.join(CREATED_FILE).exists());
        fs::remove_dir_all(&base).unwrap();
    }

    #[test]
    fn clearing_program_files_keeps_the_directory_and_config() {
        let base = temp_base("clear");
        let dir = RunDir::acquire(Some(&base), "wlan9").unwrap();
        // Nothing to clear yet.
        dir.clear_program_files().unwrap();
        dir.write_file("hostapd.conf", "x").unwrap();
        dir.write_daemon_pid(4242).unwrap();
        fs::create_dir(dir.ctrl_dir()).unwrap();
        fs::write(dir.ctrl_socket("wlan9"), "").unwrap();
        dir.clear_program_files().unwrap();
        assert!(!dir.file(DAEMON_PID_FILE).exists());
        assert!(!dir.ctrl_dir().exists());
        assert!(dir.file(OWNER_FILE).exists() && dir.file("hostapd.conf").exists());
        fs::remove_dir_all(&base).unwrap();
    }

    #[test]
    fn reads_own_process_state() {
        let pid = i32::try_from(std::process::id()).unwrap();
        let (alive, _comm) = process_state(pid).unwrap();
        assert!(alive);
        assert!(!stop_process(pid, "definitely-not-this", Duration::ZERO));
    }
}
