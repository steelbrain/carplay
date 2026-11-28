//! Running as a normal user.
//!
//! The access point, DHCP and the Bluetooth class of device need three capabilities
//! ([`Capability::ALL`]).
//! `carplay setup` gives them to this program's own file, in place, as file capabilities.
//! At startup, before any thread exists, [`init`]:
//!
//! - as root, changes nothing;
//! - with the capabilities, raises them to the ambient set, so the programs the receiver
//!   starts (hostapd or wpa_supplicant, iw, btmgmt, iptables) get them too. Capabilities
//!   that come from the file are kept only for members of [`GROUP`] (when that group
//!   exists): anyone else gets them dropped before anything runs;
//! - without them, runs without them, and `carplay check` and the home screen say what is
//!   missing. When setup gives the file the capabilities while the receiver runs, the
//!   receiver starts its file again ([`restart_target`]).

use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock, PoisonError};

/// Members of this group may use the program's capabilities (and, through the polkit rule
/// `carplay setup` installs, ask NetworkManager and firewalld for the changes the access
/// point needs).
pub const GROUP: &str = "carplay";

/// Set for the program [`restart_if_requested`] starts, so that it does not start itself
/// again when that restart did not bring the capabilities (the kernel does not apply file
/// capabilities under `no_new_privs`, a debugger, or in some containers).
pub(crate) const RESTARTED_ENV: &str = "CARPLAY_RESTARTED_FOR_CAPABILITIES";

/// A Linux capability the receiver needs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[allow(clippy::enum_variant_names)] // The kernel's names.
pub enum Capability {
    /// UDP port 67 for DHCP.
    NetBindService,
    /// Interfaces, addresses, nl80211, IPv6 sysctls, the firewall, the AP program, and
    /// btmgmt's class of device.
    NetAdmin,
    /// `SO_BINDTODEVICE` (DHCP and the CarPlay port on the AP interface) and the AP
    /// program's packet sockets.
    NetRaw,
}

impl Capability {
    /// Everything the receiver needs.
    pub const ALL: [Self; 3] = [Self::NetBindService, Self::NetAdmin, Self::NetRaw];

    /// Number from `linux/capability.h`.
    pub fn number(self) -> u32 {
        match self {
            Self::NetBindService => 10,
            Self::NetAdmin => 12,
            Self::NetRaw => 13,
        }
    }

    /// Name as `getcap` prints it.
    pub fn name(self) -> &'static str {
        match self {
            Self::NetBindService => "cap_net_bind_service",
            Self::NetAdmin => "cap_net_admin",
            Self::NetRaw => "cap_net_raw",
        }
    }

    fn bit(self) -> u64 {
        1 << self.number()
    }
}

/// Bit mask of [`Capability::ALL`].
pub fn needed_mask() -> u64 {
    Capability::ALL.iter().fold(0, |mask, cap| mask | cap.bit())
}

/// `getcap`-style list of the needed capabilities, e.g. `cap_net_admin,...+ep`.
pub fn needed_text() -> String {
    let names: Vec<&str> = Capability::ALL.iter().map(|c| c.name()).collect();
    format!("{}+ep", names.join(","))
}

/// `VFS_CAP_REVISION_2` in `security.capability`.
const VFS_CAP_REVISION_2: u32 = 0x0200_0000;
/// `VFS_CAP_REVISION_3` (adds the namespace root ID).
const VFS_CAP_REVISION_3: u32 = 0x0300_0000;
const VFS_CAP_REVISION_MASK: u32 = 0xff00_0000;
/// `VFS_CAP_FLAGS_EFFECTIVE`: the permitted set becomes effective at exec.
const VFS_CAP_FLAGS_EFFECTIVE: u32 = 0x0000_0001;

/// File capabilities, as stored in the `security.capability` extended attribute.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FileCaps {
    pub permitted: u64,
    pub inheritable: u64,
    pub effective: bool,
}

impl FileCaps {
    /// Whether these give every needed capability, effective at exec.
    pub fn grants_needed(&self) -> bool {
        self.effective && self.permitted & needed_mask() == needed_mask()
    }

    /// The attribute value (`struct vfs_cap_data`, revision 2, little-endian), as
    /// `setcap` writes it for a file outside a user namespace.
    pub fn encode(&self) -> [u8; 20] {
        let magic = VFS_CAP_REVISION_2 | (u32::from(self.effective) * VFS_CAP_FLAGS_EFFECTIVE);
        let words = [
            magic,
            low(self.permitted),
            low(self.inheritable),
            high(self.permitted),
            high(self.inheritable),
        ];
        let mut out = [0u8; 20];
        for (chunk, word) in out.as_chunks_mut::<4>().0.iter_mut().zip(words) {
            *chunk = word.to_le_bytes();
        }
        out
    }

    /// Parses a revision 2 or 3 attribute value.
    pub fn decode(data: &[u8]) -> Option<Self> {
        let word = |i: usize| -> Option<u32> {
            let bytes = data.get(i * 4..i * 4 + 4)?;
            Some(u32::from_le_bytes(bytes.try_into().ok()?))
        };
        let magic = word(0)?;
        let expected_len = match magic & VFS_CAP_REVISION_MASK {
            VFS_CAP_REVISION_2 => 20,
            VFS_CAP_REVISION_3 => 24,
            _ => return None,
        };
        if data.len() != expected_len {
            return None;
        }
        Some(Self {
            permitted: u64::from(word(1)?) | u64::from(word(3)?) << 32,
            inheritable: u64::from(word(2)?) | u64::from(word(4)?) << 32,
            effective: magic & VFS_CAP_FLAGS_EFFECTIVE != 0,
        })
    }

    /// What `carplay setup` writes: the needed capabilities, permitted and effective.
    pub fn needed() -> Self {
        Self {
            permitted: needed_mask(),
            inheritable: 0,
            effective: true,
        }
    }
}

fn low(value: u64) -> u32 {
    u32::try_from(value & 0xffff_ffff).unwrap_or(u32::MAX)
}

fn high(value: u64) -> u32 {
    u32::try_from(value >> 32).unwrap_or(u32::MAX)
}

/// What this process may do, decided once by [`init`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Privilege {
    /// Running as root: everything works as it always has.
    Root,
    /// Not root, with the needed capabilities, raised to the ambient set.
    Capabilities,
    /// The program has the capabilities, but `user` is not in [`GROUP`], so they were
    /// dropped.
    NotInGroup { user: String },
    /// Not root and without the capabilities.
    Missing,
}

static PRIVILEGE: OnceLock<Privilege> = OnceLock::new();

/// What [`init`] decided (or, if it never ran, what this process has).
pub fn current() -> Privilege {
    PRIVILEGE
        .get_or_init(|| {
            if crate::config::is_root() {
                Privilege::Root
            } else {
                Privilege::Missing
            }
        })
        .clone()
}

/// What this program's own file gives a process started from it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProgramFile {
    /// It has the needed file capabilities, on a file system that applies them.
    Capable,
    /// It does not have them: setup has not run on this file, or the file was replaced or
    /// written to since (a write clears file capabilities).
    NoCapabilities,
    /// It is on a file system mounted `nosuid`, where the kernel ignores file
    /// capabilities.
    Nosuid,
}

/// Where to put the program when its file system cannot keep or apply file capabilities.
pub const MOVE_HINT: &str = "Move the program to a file system that is not mounted nosuid \
     and keeps extended attributes, such as your home directory or ~/.local/bin (`findmnt -T \
     DIR` shows how a directory is mounted), and run setup from there.";

/// The path of this program's file (on Linux `/proc/self/exe`, which names the file
/// itself, symbolic links resolved), for the commands shown to the user and for
/// [`restart_target`].
pub fn current_exe() -> PathBuf {
    std::env::current_exe().map_or_else(|_| PathBuf::from("carplay"), without_deleted_mark)
}

/// The path in a `/proc/self/exe` link. The kernel adds " (deleted)" when the file was
/// removed or replaced since this process started; without it, the path is where the
/// replacement (a new build) is.
fn without_deleted_mark(link: PathBuf) -> PathBuf {
    match link
        .to_str()
        .and_then(|text| text.strip_suffix(" (deleted)"))
    {
        Some(path) => PathBuf::from(path),
        None => link,
    }
}

/// What this program's file, at [`current_exe`], gives a process started from it.
pub fn program_file() -> ProgramFile {
    platform::program_file(&current_exe())
}

/// The command that applies the `Setup` fixes, for a terminal.
pub fn setup_command(console: bool) -> String {
    let mut command = format!("sudo {} setup", shell_word(&current_exe()));
    if console {
        command.push_str(" --console");
    }
    command
}

/// `path` quoted for a POSIX shell if it needs it.
pub fn shell_word(path: &Path) -> String {
    let text = path.to_string_lossy();
    if !text.is_empty()
        && text
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || "/._-+:@%".contains(c))
    {
        text.into_owned()
    } else {
        format!("'{}'", text.replace('\'', "'\\''"))
    }
}

/// Why `main` starts this program's file again once the receiver has stopped.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Restart {
    /// To gain the capabilities `carplay setup` gave the file ([`restart_target`]). The new
    /// process is marked ([`RESTARTED_ENV`]), so it does not start itself again when they
    /// do not come.
    ForCapabilities,
    /// Restart on the home screen. The new process is not marked: it starts as this one was
    /// started. A mark this process has is not passed on, since it would keep the new one
    /// from restarting for capabilities that setup gives the file later.
    Asked,
}

/// A restart asked for by [`request_restart`]: the program to run with this process's
/// arguments, and why.
static RESTART: Mutex<Option<(PathBuf, Restart)>> = Mutex::new(None);

/// Asks `main` to run `program` with the same arguments once the receiver has stopped.
pub fn request_restart(program: PathBuf, why: Restart) {
    *RESTART.lock().unwrap_or_else(PoisonError::into_inner) = Some((program, why));
}

/// If a restart was asked for, replaces this process with it: the same process ID, its
/// arguments and environment (but for [`RESTARTED_ENV`], set or removed as `why` says),
/// with what was opened close-on-exec closed, the pid file's lock included. Returns only if
/// there was none, or with the error if starting it failed.
pub fn restart_if_requested() -> Option<std::io::Error> {
    let (program, why) = RESTART
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .take()?;
    tracing::info!(program = %program.display(), ?why, "restarting");
    Some(platform::exec(&program, why))
}

/// Whether this process is the receiver started again by [`restart_if_requested`] to gain
/// the capabilities ([`RESTARTED_ENV`]); without them now, it does not start itself again.
pub fn restarted_for_capabilities() -> bool {
    std::env::var_os(RESTARTED_ENV).is_some()
}

/// The program to restart into so this process gains what `carplay setup` just set up:
/// this program's own file, when it now has the capabilities this process lacks and
/// starting it again brings them.
pub fn restart_target() -> Option<PathBuf> {
    let path = current_exe();
    let gains = restart_gains(
        &current(),
        restarted_for_capabilities(),
        group_membership,
        || platform::program_file(&path),
    );
    // The kernel refuses to start a file whose capabilities it cannot all grant: the
    // restart would fail and end the receiver.
    (gains && not_in_bounding_set().is_empty()).then_some(path)
}

/// The needed capabilities that this process's capability bounding set lacks (a container
/// or a service setting). The kernel refuses to start a program file whose file
/// capabilities (with the effective bit, as setup writes them) include one of them.
pub fn not_in_bounding_set() -> Vec<Capability> {
    platform::not_in_bounding_set()
}

/// Whether starting this program's file again gives a process with `privilege` the
/// capabilities it lacks. `restarted`: this process is already such a restart.
fn restart_gains(
    privilege: &Privilege,
    restarted: bool,
    membership: impl FnOnce(&str) -> GroupMembership,
    file: impl FnOnce() -> ProgramFile,
) -> bool {
    let lacking = match privilege {
        Privilege::Root | Privilege::Capabilities => false,
        // The file has gained the capabilities since this process started, unless this
        // process is a restart for them that did not bring them.
        Privilege::Missing => !restarted,
        // Dropped for a non-member: kept once setup has added the user.
        Privilege::NotInGroup { user } => membership(user) != GroupMembership::NotMember,
    };
    lacking && file() == ProgramFile::Capable
}

/// Decides what this process may do. Call it first thing in `main`, while the process
/// has one thread (capabilities are per thread; threads started later inherit them).
pub fn init() -> Privilege {
    let privilege = platform::decide();
    let _ = PRIVILEGE.set(privilege.clone());
    privilege
}

/// Whether `user` is a member of [`GROUP`] (from the user database, so a membership
/// added a moment ago counts), and whether the group exists at all.
pub fn group_membership(user: &str) -> GroupMembership {
    platform::group_membership(user)
}

/// Whether this process has [`GROUP`] among its groups, which it got from its login when
/// that started: unlike [`group_membership`], a membership added since does not count. The
/// kernel checks these when the process opens a file.
pub fn group_in_this_process() -> bool {
    platform::group_in_this_process()
}

/// See [`group_membership`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GroupMembership {
    NoGroup,
    Member,
    NotMember,
}

/// Name of the user running this process.
pub fn user_name() -> Option<String> {
    platform::user_name()
}

#[cfg(target_os = "linux")]
mod platform {
    use std::ffi::CString;
    use std::io::Write as _;
    use std::os::fd::AsFd;
    use std::os::unix::process::CommandExt as _;
    use std::path::Path;

    use nix::unistd::{Group, Uid, User, getgrouplist, getgroups};
    use rustix::fs::StatVfsMountFlags;
    use rustix::thread::{CapabilitySet, CapabilitySets};
    use tracing::warn;

    use super::{
        Capability, FileCaps, GROUP, GroupMembership, Privilege, ProgramFile, RESTARTED_ENV,
        Restart, needed_mask,
    };

    pub(super) fn decide() -> Privilege {
        if nix::unistd::geteuid().is_root() {
            return Privilege::Root;
        }
        let sets = match rustix::thread::capabilities(None) {
            Ok(sets) => sets,
            Err(err) => {
                warn!("could not read this process's capabilities: {err}");
                return Privilege::Missing;
            }
        };
        let needed = CapabilitySet::from_bits_retain(needed_mask());
        if sets.permitted.contains(needed) {
            // Already ambient: whoever started us (systemd's AmbientCapabilities=, an
            // administrator) granted them on purpose. Otherwise they come from the file.
            let granted_by_parent = Capability::ALL.iter().all(|&cap| {
                rustix::thread::capability_is_in_ambient_set(flag(cap)).unwrap_or(false)
            });
            if !granted_by_parent {
                let user = user_name().unwrap_or_else(|| Uid::current().to_string());
                if group_membership(&user) == GroupMembership::NotMember {
                    drop_all();
                    return Privilege::NotInGroup { user };
                }
            }
            if let Err(err) = raise_ambient(sets) {
                warn!(
                    "could not pass the network capabilities on to helper programs ({err}); \
                     the access point may fail to start"
                );
            }
            return Privilege::Capabilities;
        }
        if std::env::var_os(RESTARTED_ENV).is_some() {
            warn!(
                "started again to use the network capabilities of {}, but the kernel did not \
                 apply them (no_new_privs, a debugger or a container can stop it); not \
                 starting again",
                super::current_exe().display()
            );
        }
        Privilege::Missing
    }

    fn flag(cap: Capability) -> CapabilitySet {
        CapabilitySet::from_bits_retain(1 << cap.number())
    }

    /// Adds the needed capabilities to the inheritable set (a precondition) and then to
    /// the ambient set, so they survive `execve` of programs without file capabilities.
    fn raise_ambient(mut sets: CapabilitySets) -> rustix::io::Result<()> {
        let needed = CapabilitySet::from_bits_retain(needed_mask());
        sets.inheritable |= needed;
        sets.effective |= needed;
        rustix::thread::set_capabilities(None, sets)?;
        for cap in Capability::ALL {
            rustix::thread::configure_capability_in_ambient_set(flag(cap), true)?;
        }
        Ok(())
    }

    fn drop_all() {
        let empty = CapabilitySets {
            effective: CapabilitySet::empty(),
            permitted: CapabilitySet::empty(),
            inheritable: CapabilitySet::empty(),
        };
        let _ = rustix::thread::clear_ambient_capability_set();
        if let Err(err) = rustix::thread::set_capabilities(None, empty) {
            // Should not happen (dropping is always allowed); stop rather than run with
            // capabilities this user may not have.
            let _ = writeln!(
                std::io::stderr(),
                "error: could not drop capabilities: {err}"
            );
            std::process::exit(1);
        }
    }

    pub(super) fn user_name() -> Option<String> {
        User::from_uid(Uid::current())
            .ok()
            .flatten()
            .map(|u| u.name)
    }

    pub(super) fn group_membership(user: &str) -> GroupMembership {
        let Ok(Some(group)) = Group::from_name(GROUP) else {
            return GroupMembership::NoGroup;
        };
        let in_database = User::from_name(user)
            .ok()
            .flatten()
            .and_then(|u| {
                let name = CString::new(u.name).ok()?;
                getgrouplist(&name, u.gid).ok()
            })
            .is_some_and(|groups| groups.contains(&group.gid));
        // This process's own groups count too (for example after `newgrp`).
        let in_process = user_name().as_deref() == Some(user) && has_group(group.gid);
        if in_database || in_process {
            GroupMembership::Member
        } else {
            GroupMembership::NotMember
        }
    }

    pub(super) fn group_in_this_process() -> bool {
        matches!(Group::from_name(GROUP), Ok(Some(group)) if has_group(group.gid))
    }

    fn has_group(gid: nix::unistd::Gid) -> bool {
        getgroups().is_ok_and(|groups| groups.contains(&gid)) || nix::unistd::getegid() == gid
    }

    /// Replaces this process with `program`, same arguments (the first, the name it was
    /// started by, too) and environment, marked as a restart for capabilities
    /// ([`RESTARTED_ENV`]) or not, as `why` says. Returns only on failure.
    pub(super) fn exec(program: &Path, why: Restart) -> std::io::Error {
        let mut args = std::env::args_os();
        let mut command = std::process::Command::new(program);
        if let Some(name) = args.next() {
            command.arg0(name);
        }
        command.args(args);
        match why {
            Restart::ForCapabilities => command.env(RESTARTED_ENV, "1"),
            Restart::Asked => command.env_remove(RESTARTED_ENV),
        };
        command.exec()
    }

    pub(super) fn not_in_bounding_set() -> Vec<Capability> {
        Capability::ALL
            .into_iter()
            .filter(|&cap| {
                !rustix::thread::capability_is_in_bounding_set(flag(cap)).unwrap_or(true)
            })
            .collect()
    }

    pub(super) fn program_file(path: &Path) -> ProgramFile {
        let nosuid = rustix::fs::statvfs(path)
            .is_ok_and(|vfs| vfs.f_flag.contains(StatVfsMountFlags::NOSUID));
        if nosuid {
            ProgramFile::Nosuid
        } else if file_caps(path).is_some_and(|caps| caps.grants_needed()) {
            ProgramFile::Capable
        } else {
            ProgramFile::NoCapabilities
        }
    }

    /// The file capabilities of `path`, if it has any.
    fn file_caps(path: &Path) -> Option<FileCaps> {
        let mut buf = [0u8; 64];
        let len = rustix::fs::getxattr(path, "security.capability", &mut buf[..]).ok()?;
        FileCaps::decode(buf.get(..len)?)
    }

    /// The file capabilities of the open file `fd`, if it has any.
    pub(crate) fn fd_file_caps(fd: impl AsFd) -> Option<FileCaps> {
        let mut buf = [0u8; 64];
        let len = rustix::fs::fgetxattr(fd, "security.capability", &mut buf[..]).ok()?;
        FileCaps::decode(buf.get(..len)?)
    }

    /// Writes `caps` as the file capabilities of the open file `fd` (needs
    /// `CAP_SETFCAP`: root).
    pub(crate) fn set_fd_file_caps(fd: impl AsFd, caps: FileCaps) -> rustix::io::Result<()> {
        rustix::fs::fsetxattr(
            fd,
            "security.capability",
            &caps.encode(),
            rustix::fs::XattrFlags::empty(),
        )
    }
}

#[cfg(not(target_os = "linux"))]
mod platform {
    use std::path::Path;

    use super::{Capability, GroupMembership, Privilege, ProgramFile, Restart};

    pub(super) fn not_in_bounding_set() -> Vec<Capability> {
        Vec::new()
    }

    pub(super) fn decide() -> Privilege {
        if crate::config::is_root() {
            Privilege::Root
        } else {
            Privilege::Missing
        }
    }

    pub(super) fn user_name() -> Option<String> {
        std::env::var("USER").ok()
    }

    pub(super) fn group_membership(_user: &str) -> GroupMembership {
        GroupMembership::NoGroup
    }

    pub(super) fn group_in_this_process() -> bool {
        false
    }

    pub(super) fn exec(_program: &Path, _why: Restart) -> std::io::Error {
        std::io::Error::other("restarting is only supported on Linux")
    }

    pub(super) fn program_file(_path: &Path) -> ProgramFile {
        ProgramFile::NoCapabilities
    }
}

#[cfg(target_os = "linux")]
pub(crate) use platform::{fd_file_caps, set_fd_file_caps};

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn needed_capabilities() {
        assert_eq!(needed_mask(), 0x3400);
        assert_eq!(
            needed_text(),
            "cap_net_bind_service,cap_net_admin,cap_net_raw+ep"
        );
    }

    #[test]
    fn encodes_like_setcap() {
        // `setcap cap_net_admin,cap_net_raw,cap_net_bind_service+ep FILE`, then
        // `getfattr -n security.capability -e hex FILE`:
        // 0x0100000200340000000000000000000000000000
        let expected = [
            0x01, 0x00, 0x00, 0x02, 0x00, 0x34, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
            0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
        ];
        assert_eq!(FileCaps::needed().encode(), expected);
        assert_eq!(FileCaps::decode(&expected), Some(FileCaps::needed()));
        assert!(FileCaps::needed().grants_needed());
    }

    #[test]
    fn decodes_revision_3_and_rejects_garbage() {
        // Revision 3 (written inside a user namespace): permitted cap_net_raw only, not
        // effective, root ID 1000.
        let v3 = [
            0x00, 0x00, 0x00, 0x03, 0x00, 0x20, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
            0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0xe8, 0x03, 0x00, 0x00,
        ];
        let caps = FileCaps::decode(&v3).unwrap();
        assert_eq!(caps.permitted, 1 << 13);
        assert!(!caps.effective);
        assert!(!caps.grants_needed());
        assert_eq!(FileCaps::decode(&v3[..20]), None);
        assert_eq!(FileCaps::decode(&[0; 20]), None);
        assert_eq!(FileCaps::decode(&[]), None);
    }

    #[test]
    fn upper_capability_words() {
        let caps = FileCaps {
            permitted: 1 << 40 | 1,
            inheritable: 1 << 33,
            effective: false,
        };
        assert_eq!(FileCaps::decode(&caps.encode()), Some(caps));
    }

    #[test]
    fn shell_words() {
        assert_eq!(
            shell_word(Path::new("/home/me/carplay/carplay")),
            "/home/me/carplay/carplay"
        );
        assert_eq!(shell_word(Path::new("/tmp/my dir/x")), "'/tmp/my dir/x'");
        assert_eq!(shell_word(Path::new("/tmp/it's")), "'/tmp/it'\\''s'");
    }

    #[test]
    fn the_program_path_is_where_a_replacement_would_be() {
        assert_eq!(
            without_deleted_mark(PathBuf::from("/home/me/carplay/carplay")),
            Path::new("/home/me/carplay/carplay")
        );
        // Replaced by a new build since this process started: the new build is there.
        assert_eq!(
            without_deleted_mark(PathBuf::from("/home/me/carplay/carplay (deleted)")),
            Path::new("/home/me/carplay/carplay")
        );
        assert_eq!(
            without_deleted_mark(PathBuf::from("/home/me/(deleted)/carplay")),
            Path::new("/home/me/(deleted)/carplay")
        );
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn the_program_path_names_this_test_binary() {
        use std::os::unix::fs::MetadataExt as _;

        let path = current_exe();
        assert!(path.is_absolute(), "{}", path.display());
        let named = std::fs::metadata(&path).unwrap();
        let running = std::fs::metadata("/proc/self/exe").unwrap();
        assert_eq!((named.dev(), named.ino()), (running.dev(), running.ino()));
    }

    #[test]
    fn a_restart_only_when_it_brings_the_capabilities() {
        let member = |_: &str| GroupMembership::Member;
        let capable = || ProgramFile::Capable;
        let missing = Privilege::Missing;
        // Setup gave the file the capabilities after this process started.
        assert!(restart_gains(&missing, false, member, capable));
        // Not again when that restart did not bring them (no loop).
        assert!(!restart_gains(&missing, true, member, capable));
        // Nothing to gain from a file without them, or one the kernel ignores.
        assert!(!restart_gains(&missing, false, member, || {
            ProgramFile::NoCapabilities
        }));
        assert!(!restart_gains(&missing, false, member, || {
            ProgramFile::Nosuid
        }));
        // Already has them.
        for privilege in [Privilege::Root, Privilege::Capabilities] {
            assert!(!restart_gains(&privilege, false, member, || {
                panic!("the file is not looked at")
            }));
        }
        // Dropped for a non-member: only once setup has added them, else every recheck
        // would restart into the same refusal.
        let not_in_group = Privilege::NotInGroup { user: "me".into() };
        assert!(!restart_gains(
            &not_in_group,
            false,
            |user| {
                assert_eq!(user, "me");
                GroupMembership::NotMember
            },
            capable
        ));
        assert!(restart_gains(&not_in_group, false, member, capable));
        assert!(restart_gains(&not_in_group, true, member, capable));
        assert!(restart_gains(
            &not_in_group,
            false,
            |_| GroupMembership::NoGroup,
            capable
        ));
    }
}
