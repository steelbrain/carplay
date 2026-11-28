//! The running receiver's process ID, so `carplay pair` can reach it, and the lock that
//! keeps a second receiver off the same state directory.
//!
//! The receiver writes `carplay.pid` in its state directory once it handles `SIGUSR1`, and
//! holds an exclusive lock on it for as long as it runs. `SIGUSR1` makes it open a
//! Bluetooth pairing window. `carplay pair` sends the signal only while the lock is held:
//! a file left by a receiver that died names a process ID that may since belong to another
//! program, which `SIGUSR1` would terminate. A receiver that finds the lock held does not
//! start ([`AlreadyRunning`]): its repairs would undo the firewalld and Bluetooth changes
//! the running one has made, and the two would write over each other's state.
//!
//! The lock is `flock`'s, held by the open file: the kernel lets go of it when the receiver
//! exits, also when it is killed, so a file left behind does not count. The file is opened
//! close-on-exec, so when the receiver starts its own file again
//! (`privilege::restart_if_requested`) the program it becomes does not hold it.

use std::fs::{File, OpenOptions, TryLockError};
use std::io::{Read as _, Write as _};
use std::path::{Path, PathBuf};
use std::process::Command;

use anyhow::{Context as _, Result, bail};

/// File name inside the state directory.
pub const PID_FILE_NAME: &str = "carplay.pid";

/// Another receiver holds the lock on the pid file: it runs with this state directory.
#[derive(Debug)]
pub struct AlreadyRunning {
    /// Its process ID, once it has written it.
    pub pid: Option<u32>,
    /// The pid file.
    pub path: PathBuf,
}

impl std::fmt::Display for AlreadyRunning {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self.pid {
            Some(pid) => write!(f, "another receiver is already running (process {pid}")?,
            None => f.write_str("another receiver is already starting (its process")?,
        }
        write!(
            f,
            " holds {}); only one can run with this state directory, so stop it first",
            self.path.display()
        )
    }
}

impl std::error::Error for AlreadyRunning {}

/// The locked pid file of this process; unlocked and removed when dropped.
#[derive(Debug)]
pub struct PidFile {
    path: PathBuf,
    /// Holds the lock.
    file: File,
}

impl PidFile {
    /// Writes this process's ID to `dir/carplay.pid` and locks it.
    ///
    /// # Errors
    ///
    /// [`AlreadyRunning`] if another receiver holds it; another error if it cannot be
    /// opened, locked or written.
    pub fn create(dir: &Path) -> Result<Self> {
        let path = dir.join(PID_FILE_NAME);
        // A receiver that stops removes the file and then unlocks it, so a file opened just
        // before that is locked just after it, no longer at `path` where `carplay pair`
        // looks: then it is opened again.
        for _ in 0..3 {
            let mut file = OpenOptions::new()
                .read(true)
                .write(true)
                .create(true)
                .truncate(false)
                .open(&path)
                .with_context(|| format!("opening {}", path.display()))?;
            if !lock(&file).with_context(|| format!("locking {}", path.display()))? {
                let pid = read_pid(&mut file).ok();
                return Err(AlreadyRunning { pid, path }.into());
            }
            if !is_at(&file, &path) {
                continue;
            }
            file.set_len(0)
                .and_then(|()| file.write_all(format!("{}\n", std::process::id()).as_bytes()))
                .with_context(|| format!("writing {}", path.display()))?;
            return Ok(Self { path, file });
        }
        bail!(
            "{} was removed each time it was locked; is another receiver starting and stopping?",
            path.display()
        )
    }
}

/// How often, and how far apart, [`lock`] tries a lock that is held.
const LOCK_TRIES: u32 = 10;
const LOCK_RETRY: std::time::Duration = std::time::Duration::from_millis(20);

/// Locks `file` for this receiver; `false` if another holds it. `carplay pair` and
/// `carplay forget` hold a shared lock on it for an instant while they look for a receiver
/// ([`held`]), so a held lock is tried again for a moment before it is taken for another
/// receiver's, which holds it for as long as it runs.
fn lock(file: &File) -> std::io::Result<bool> {
    for _ in 1..LOCK_TRIES {
        match file.try_lock() {
            Ok(()) => return Ok(true),
            Err(TryLockError::WouldBlock) => std::thread::sleep(LOCK_RETRY),
            Err(TryLockError::Error(err)) => return Err(err),
        }
    }
    match file.try_lock() {
        Ok(()) => Ok(true),
        Err(TryLockError::WouldBlock) => Ok(false),
        Err(TryLockError::Error(err)) => Err(err),
    }
}

/// Whether `file` is the one at `path`, not one removed from there since it was opened.
fn is_at(file: &File, path: &Path) -> bool {
    use std::os::unix::fs::MetadataExt as _;
    match (file.metadata(), std::fs::metadata(path)) {
        (Ok(open), Ok(named)) => open.dev() == named.dev() && open.ino() == named.ino(),
        _ => false,
    }
}

impl Drop for PidFile {
    fn drop(&mut self) {
        // Still locked by us, so no other receiver has written it.
        let _ = std::fs::remove_file(&self.path);
        let _ = self.file.unlock();
    }
}

/// The process ID in a pid file, read from where `file` is (its start, once opened).
fn read_pid(file: &mut File) -> Result<u32> {
    let mut text = String::new();
    file.read_to_string(&mut text)?;
    Ok(text.trim().parse()?)
}

/// Whether a receiver runs with state directory `dir`: one holds the lock on its pid file
/// (it may not have written its process ID yet). `false` if that cannot be checked.
pub fn is_running(dir: &Path) -> bool {
    held(dir).is_ok_and(|held| held.is_some())
}

/// The receiver's process ID if one runs with state directory `dir` (it holds the lock).
fn running_receiver(dir: &Path) -> Result<Option<u32>> {
    let Some((mut file, path)) = held(dir)? else {
        return Ok(None);
    };
    let pid = read_pid(&mut file)
        .with_context(|| format!("{} does not hold a process ID", path.display()))?;
    Ok(Some(pid))
}

/// The pid file in `dir`, open, if a receiver holds its lock.
fn held(dir: &Path) -> Result<Option<(File, PathBuf)>> {
    let path = dir.join(PID_FILE_NAME);
    let file = match File::open(&path) {
        Ok(file) => file,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(err) if err.kind() == std::io::ErrorKind::PermissionDenied => bail!(
            "cannot read {}: run this as the same user as the receiver (for example with sudo)",
            path.display()
        ),
        Err(err) => return Err(err).with_context(|| format!("opening {}", path.display())),
    };
    match file.try_lock_shared() {
        // Nobody holds it: the receiver that wrote it is gone.
        Ok(()) => Ok(None),
        Err(TryLockError::WouldBlock) => Ok(Some((file, path))),
        Err(TryLockError::Error(err)) => {
            Err(err).with_context(|| format!("checking the lock on {}", path.display()))
        }
    }
}

/// Fails if a receiver runs with state directory `dir`: it keeps the state in memory and
/// would write the old contents back over a change made from outside (`carplay forget`).
///
/// # Errors
///
/// If a receiver is running, or the lock cannot be checked.
pub fn ensure_not_running(dir: &Path, what: &str) -> Result<()> {
    if let Some(pid) = running_receiver(dir)?
        && pid != std::process::id()
    {
        bail!(
            "the receiver is running (process {pid}), and it would undo this; {what}, or stop \
             the receiver first"
        );
    }
    Ok(())
}

/// Asks the receiver running with state directory `dir` to open a pairing window; returns
/// its process ID.
///
/// # Errors
///
/// If no receiver runs there, or the signal cannot be sent.
pub fn request_pairing(dir: &Path) -> Result<u32> {
    let Some(pid) = running_receiver(dir)? else {
        // By its path: the program is not in `PATH`.
        bail!(
            "the receiver is not running (no locked {} in {}); start it with `{}`",
            PID_FILE_NAME,
            dir.display(),
            crate::privilege::shell_word(&crate::privilege::current_exe())
        );
    };
    if pid == std::process::id() {
        bail!("{} names this process", dir.join(PID_FILE_NAME).display());
    }
    let status = Command::new("kill")
        .args(["-USR1", &pid.to_string()])
        .status()
        .context("running kill")?;
    if !status.success() {
        bail!("kill -USR1 {pid} failed ({status}); run this as the same user as the receiver");
    }
    Ok(pid)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_dir(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("carplay-{name}-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn locked_while_running_and_removed_after() {
        let dir = temp_dir("pidfile");
        let file = PidFile::create(&dir).unwrap();
        assert_eq!(running_receiver(&dir).unwrap(), Some(std::process::id()));
        assert!(
            PidFile::create(&dir).is_err(),
            "a second receiver must be refused"
        );
        drop(file);
        assert_eq!(running_receiver(&dir).unwrap(), None);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_second_receiver_is_told_the_running_ones_process_id() {
        let dir = temp_dir("pidfile-second");
        let first = PidFile::create(&dir).unwrap();
        assert!(is_running(&dir));
        let err = PidFile::create(&dir).unwrap_err();
        let running = err
            .downcast_ref::<AlreadyRunning>()
            .expect("AlreadyRunning");
        assert_eq!(running.pid, Some(std::process::id()));
        assert_eq!(running.path, dir.join(PID_FILE_NAME));
        assert!(
            err.to_string().starts_with(&format!(
                "another receiver is already running (process {} holds ",
                std::process::id()
            )),
            "{err}"
        );
        // The running one's file is left as it is.
        let text = std::fs::read_to_string(dir.join(PID_FILE_NAME)).unwrap();
        assert_eq!(text, format!("{}\n", std::process::id()));
        // One that has locked the file but not written its process ID yet.
        first.file.set_len(0).unwrap();
        let err = PidFile::create(&dir).unwrap_err();
        assert_eq!(err.downcast_ref::<AlreadyRunning>().unwrap().pid, None);
        assert!(
            err.to_string()
                .starts_with("another receiver is already starting"),
            "{err}"
        );
        drop(first);
        assert!(!is_running(&dir));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// `carplay pair` looking for the receiver as it starts holds a shared lock for an
    /// instant: the receiver starts all the same.
    #[test]
    fn a_command_looking_for_the_receiver_does_not_keep_it_from_starting() {
        let dir = temp_dir("pidfile-probe");
        let path = dir.join(PID_FILE_NAME);
        std::fs::write(&path, "").unwrap();
        let probe = File::open(&path).unwrap();
        probe.lock_shared().unwrap();
        let done = std::thread::spawn(move || {
            std::thread::sleep(std::time::Duration::from_millis(50));
            drop(probe);
        });
        let file = PidFile::create(&dir).unwrap();
        done.join().unwrap();
        assert_eq!(running_receiver(&dir).unwrap(), Some(std::process::id()));
        drop(file);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// A receiver that was killed (SIGKILL, a power cut) leaves its file: the lock went
    /// with its process, so the next one starts.
    #[test]
    fn a_file_left_by_a_killed_receiver_does_not_block() {
        let dir = temp_dir("pidfile-killed");
        std::fs::write(dir.join(PID_FILE_NAME), "4242\n").unwrap();
        assert!(!is_running(&dir));
        let file = PidFile::create(&dir).unwrap();
        assert_eq!(
            std::fs::read_to_string(dir.join(PID_FILE_NAME)).unwrap(),
            format!("{}\n", std::process::id())
        );
        drop(file);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// The receiver starting its own file again (`privilege::restart_if_requested`) execs
    /// with the lock released, and if it had not let go of it first, the kernel closes the
    /// file at the exec: the program it becomes can lock it again.
    #[cfg(target_os = "linux")]
    #[test]
    fn the_lock_does_not_outlive_an_exec() {
        let dir = temp_dir("pidfile-exec");
        let file = PidFile::create(&dir).unwrap();
        let flags = rustix::io::fcntl_getfd(&file.file).unwrap();
        assert!(flags.contains(rustix::io::FdFlags::CLOEXEC));
        drop(file);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_file_removed_by_a_stopping_receiver_is_not_kept() {
        let dir = temp_dir("pidfile-removed");
        let path = dir.join(PID_FILE_NAME);
        let first = PidFile::create(&dir).unwrap();
        // A second receiver opens the file just before the first stops, and locks it just
        // after the first removed and unlocked it.
        let opened = File::open(&path).unwrap();
        drop(first);
        opened.try_lock().unwrap();
        assert!(!path.exists());
        assert!(!is_at(&opened, &path), "the lock is on a removed file");
        drop(opened);
        // Opened again, the file is where `carplay pair` looks.
        let second = PidFile::create(&dir).unwrap();
        assert!(is_at(&second.file, &path));
        assert_eq!(running_receiver(&dir).unwrap(), Some(std::process::id()));
        drop(second);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn stale_file_is_not_a_receiver() {
        let dir = temp_dir("pidfile-stale");
        std::fs::write(dir.join(PID_FILE_NAME), "1\n").unwrap();
        assert_eq!(running_receiver(&dir).unwrap(), None);
        let err = request_pairing(&dir).unwrap_err().to_string();
        // How to start it: by this program's path, which is not in `PATH`.
        let program = crate::privilege::shell_word(&crate::privilege::current_exe());
        assert!(
            err.ends_with(&format!("start it with `{program}`")),
            "{err}"
        );
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn outside_changes_wait_for_the_receiver_to_stop() {
        let dir = temp_dir("pidfile-busy");
        assert!(ensure_not_running(&dir, "use Forget").is_ok());
        let file = PidFile::create(&dir).unwrap();
        // The lock is held; the file names another process, as for a real receiver.
        std::fs::write(dir.join(PID_FILE_NAME), "4242\n").unwrap();
        let err = ensure_not_running(&dir, "use Forget on its screen")
            .unwrap_err()
            .to_string();
        assert!(
            err.contains("process 4242") && err.contains("use Forget on its screen"),
            "{err}"
        );
        drop(file);
        assert!(ensure_not_running(&dir, "use Forget").is_ok());
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn never_signals_itself() {
        let dir = temp_dir("pidfile-self");
        let _file = PidFile::create(&dir).unwrap();
        let err = request_pairing(&dir).unwrap_err().to_string();
        assert!(err.contains("names this process"), "{err}");
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
